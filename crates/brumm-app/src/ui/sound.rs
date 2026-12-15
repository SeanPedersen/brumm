//! "Sound" settings (desktop; ☰ menu and the cog in the call bar): microphone and speaker,
//! input volume with a live level meter (clipping and the gate threshold marked), noise
//! suppression, automatic gain, noise gate, output volume, and "Test microphone", which plays
//! back what the other side of a call would hear.
//!
//! Every change goes to [`brumm_audio::Controls`] at once, so a running call hears it, and is
//! written to the profile's `sound-settings` file when the pointer is released. While the
//! window is open and no call runs, a [`brumm_audio::MicMonitor`] keeps the microphone open
//! for the meter. Nothing here loads before the window opens or a call starts.

#[cfg(not(target_family = "wasm"))]
pub use native::SoundUi;

/// The browser has no call audio yet, so there is nothing to set.
#[cfg(target_family = "wasm")]
#[derive(Default)]
pub struct SoundUi;

#[cfg(target_family = "wasm")]
impl SoundUi {
    pub const SUPPORTED: bool = false;

    pub fn open(&mut self) {}

    pub fn show(&mut self, _ctx: &egui::Context, _call_running: bool) {}
}

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::sync::mpsc;

    use brumm_audio::{
        Controls, DeviceChoice, DeviceList, MeterReading, MicMonitor, MicTest, SoundSettings,
        TEST_SECONDS, TestPhase,
        settings::{GATE_THRESHOLD_RANGE_DB, INPUT_GAIN_RANGE_DB, OUTPUT_VOLUME_RANGE},
    };
    use egui::{Color32, Rect, Sense, Stroke, Vec2, vec2};
    use web_time::{Duration, Instant};

    use crate::ui::theme;

    const DIALOG_WIDTH: f32 = 440.0;
    const METER_HEIGHT: f32 = 10.0;
    /// The meter's scale in dBFS.
    const METER_FLOOR_DB: f32 = -60.0;
    const METER_TOP_DB: f32 = 0.0;
    /// Above these the bar turns yellow, then red.
    const METER_WARN_DB: f32 = -12.0;
    const METER_HOT_DB: f32 = -3.0;
    /// The bar falls this fast, so speech reads as a steady level.
    const METER_FALL_DB_PER_SECOND: f32 = 30.0;
    /// No new frame for this long: no microphone stream runs.
    const METER_STALE: Duration = Duration::from_millis(400);
    /// "Clipping" stays lit this long after the last clipped frame.
    const CLIP_SHOWN: Duration = Duration::from_millis(1_500);
    const METER_REPAINT: Duration = Duration::from_millis(33);
    const LAMP_RADIUS: f32 = 5.0;
    const METER_GREEN: Color32 = Color32::from_rgb(0x4F, 0xAE, 0x5C);
    const METER_YELLOW: Color32 = Color32::from_rgb(0xE0, 0xB8, 0x3A);
    const PERCENT: f32 = 100.0;
    const SECTION_GAP: f32 = 10.0;
    const NOISE_SUPPRESSION_HINT: &str =
        "Removes steady background noise: fans, hiss, hum, traffic";
    const AUTO_GAIN_HINT: &str = "Keeps your voice at an even level, whether you whisper or shout";
    const GATE_HINT: &str = "Mutes the microphone while you are not speaking. Raise the threshold \
                             until the bar stays below the line when you are silent";
    /// Slider share of the dialog width when label and slider share a row.
    const SLIDER_SHARE: f32 = 0.55;
    /// Room right of a slider for its value box ("-12.0 dB").
    const SLIDER_VALUE_ROOM: f32 = 96.0;

    pub struct SoundUi {
        controls: Controls,
        open: bool,
        draft: SoundSettings,
        devices: Devices,
        monitor: Option<MicMonitor>,
        test: Option<MicTest>,
        meter: MeterDisplay,
        /// Desktop: the call runs in `brumm --background`; its microphone's meter comes from there.
        call_meter: Option<MeterReading>,
        /// Changed since the last save.
        dirty: bool,
    }

    enum Devices {
        NotListed,
        Listing(mpsc::Receiver<DeviceList>),
        Listed(DeviceList),
    }

    impl SoundUi {
        pub const SUPPORTED: bool = true;

        /// `controls` is shared with the call audio; nothing is read yet.
        pub fn new(controls: Controls) -> Self {
            Self {
                controls,
                open: false,
                draft: SoundSettings::default(),
                devices: Devices::NotListed,
                monitor: None,
                test: None,
                meter: MeterDisplay::default(),
                call_meter: None,
                dirty: false,
            }
        }

        pub fn controls(&self) -> &Controls {
            &self.controls
        }

        pub fn is_open(&self) -> bool {
            self.open
        }

        /// The meter to show instead of this process's own (`None`: its own).
        #[cfg(desktop)]
        pub fn set_call_meter(&mut self, reading: Option<MeterReading>) {
            if reading.is_some() != self.call_meter.is_some()
                && let Some(reading) = reading.or_else(|| Some(self.controls.meter()))
            {
                // Another source counts frames differently: no false clip or stale state.
                self.meter.rebase(reading);
            }
            self.call_meter = reading;
        }

        pub fn open(&mut self) {
            if self.open {
                return;
            }
            self.open = true;
            self.draft = self.controls.settings();
            // Listing can take a moment (ALSA probes devices): never on the UI thread.
            let (sender, receiver) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("brumm-audio-devices".to_owned())
                .spawn(move || {
                    let _ = sender.send(brumm_audio::list_devices());
                });
            self.devices = match spawned {
                Ok(_) => Devices::Listing(receiver),
                Err(_) => Devices::Listed(DeviceList::default()),
            };
        }

        /// The window, if open; also runs the meter's microphone while it is needed.
        pub fn show(&mut self, ctx: &egui::Context, call_running: bool) {
            if let Devices::Listing(receiver) = &self.devices
                && let Ok(list) = receiver.try_recv()
            {
                self.devices = Devices::Listed(list);
            }
            self.update_monitor(call_running);
            if !self.open {
                return;
            }
            let mut open = true;
            let layout = Layout::of(ctx);
            theme::dialog("Sound", ctx, DIALOG_WIDTH)
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.contents(ui, layout, call_running);
                    });
                });
            if self.draft != self.controls.settings() {
                self.controls.set(self.draft.clone());
                self.dirty = true;
            }
            let pointer_down = ctx.input(|input| input.pointer.any_down());
            if self.dirty && (!pointer_down || !open) {
                self.save();
            }
            if !open {
                self.close();
            }
            ctx.request_repaint_after(METER_REPAINT);
        }

        fn close(&mut self) {
            self.open = false;
            self.test = None;
            self.monitor = None;
            self.devices = Devices::NotListed;
        }

        fn save(&mut self) {
            self.dirty = false;
            if let Err(err) = self.controls.save() {
                tracing::warn!(?err, "could not save the sound settings");
            }
        }

        /// The meter needs a microphone: the call's, the test's, or its own.
        fn update_monitor(&mut self, call_running: bool) {
            let testing = self
                .test
                .as_ref()
                .is_some_and(|test| matches!(test.phase(), TestPhase::Recording { .. }));
            let wanted = self.open && !call_running && !testing;
            if !wanted {
                self.monitor = None;
                return;
            }
            if self.monitor.is_none() {
                match MicMonitor::start(&self.controls) {
                    Ok(monitor) => self.monitor = Some(monitor),
                    Err(err) => tracing::warn!(?err, "could not start the level meter"),
                }
            }
        }

        fn contents(&mut self, ui: &mut egui::Ui, layout: Layout, call_running: bool) {
            ui.spacing_mut().slider_width = if layout.stacked {
                (ui.available_width() - SLIDER_VALUE_ROOM).max(1.0)
            } else {
                DIALOG_WIDTH * SLIDER_SHARE
            };
            ui.strong("Microphone");
            let listed = match &self.devices {
                Devices::Listed(list) => Some(&list.inputs),
                _ => None,
            };
            device_picker(ui, "microphone", listed, &mut self.draft.input_device);
            layout.row(ui, |ui| {
                ui.label("Input volume");
                ui.add(
                    egui::Slider::new(&mut self.draft.input_gain_db, INPUT_GAIN_RANGE_DB)
                        .suffix(" dB")
                        .step_by(0.5),
                );
            });
            let reading = self.call_meter.unwrap_or_else(|| self.controls.meter());
            let gate = self.draft.gate.then_some(self.draft.gate_threshold_db);
            self.meter.show(ui, reading, gate);
            if let Some(error) = self.monitor.as_mut().and_then(MicMonitor::error) {
                ui.colored_label(theme::DANGER, format!("Microphone unavailable: {error}"));
            }
            if reading.high_floor && self.meter.is_live(reading) {
                ui.colored_label(
                    METER_YELLOW,
                    "Your microphone is very noisy before brumm processes it. Lower the \
                     microphone volume or \"Mic Boost\" in your system's sound settings.",
                );
            }
            ui.add_space(SECTION_GAP / 2.0);
            let suppression = ui.checkbox(&mut self.draft.noise_suppression, "Noise suppression");
            layout.explained(ui, suppression, NOISE_SUPPRESSION_HINT);
            let auto_gain = ui.checkbox(&mut self.draft.auto_gain, "Automatic gain");
            layout.explained(ui, auto_gain, AUTO_GAIN_HINT);
            let gate = layout.row(ui, |ui| {
                let gate = ui.checkbox(&mut self.draft.gate, "Noise gate");
                if self.draft.gate {
                    ui.add(
                        egui::Slider::new(
                            &mut self.draft.gate_threshold_db,
                            GATE_THRESHOLD_RANGE_DB,
                        )
                        .suffix(" dB")
                        .step_by(1.0),
                    );
                }
                gate
            });
            layout.explained(ui, gate, GATE_HINT);
            ui.add_space(SECTION_GAP / 2.0);
            self.test_row(ui, layout, call_running);

            ui.add_space(SECTION_GAP);
            ui.separator();
            ui.strong("Speaker");
            let listed = match &self.devices {
                Devices::Listed(list) => Some(&list.outputs),
                _ => None,
            };
            device_picker(ui, "speaker", listed, &mut self.draft.output_device);
            layout.row(ui, |ui| {
                ui.label("Output volume");
                let mut percent = self.draft.output_volume * PERCENT;
                let range =
                    OUTPUT_VOLUME_RANGE.start() * PERCENT..=OUTPUT_VOLUME_RANGE.end() * PERCENT;
                if ui
                    .add(
                        egui::Slider::new(&mut percent, range)
                            .suffix(" %")
                            .step_by(5.0),
                    )
                    .changed()
                {
                    self.draft.output_volume = percent / PERCENT;
                }
            });
            ui.add_space(SECTION_GAP);
            ui.label(
                egui::RichText::new(
                    "Use a headset: brumm has no echo cancellation yet, so a speaker's sound \
                     can reach your microphone and the other side hears an echo.",
                )
                .color(theme::MUTED_TEXT),
            );
        }

        fn test_row(&mut self, ui: &mut egui::Ui, layout: Layout, call_running: bool) {
            let phase = self.test.as_ref().map(MicTest::phase);
            let running = matches!(
                phase,
                Some(TestPhase::Recording { .. } | TestPhase::Playing { .. })
            );
            layout.row(ui, |ui| {
                let label = if running { "Stop" } else { "Test microphone" };
                let button = ui
                    .add_enabled(!call_running, egui::Button::new(label))
                    .on_hover_text(format!(
                        "Records {TEST_SECONDS} s and plays it back as the other side hears it"
                    ))
                    .on_disabled_hover_text("Not during a call");
                if button.clicked() {
                    self.test = (!running).then(|| MicTest::start(&self.controls));
                }
                match phase {
                    Some(TestPhase::Recording { progress }) => {
                        ui.add(egui::ProgressBar::new(progress).text("Recording… say something"));
                    }
                    Some(TestPhase::Playing { progress }) => {
                        ui.add(egui::ProgressBar::new(progress).text("Playing back…"));
                    }
                    Some(TestPhase::Failed(error)) => {
                        ui.colored_label(theme::DANGER, error);
                    }
                    Some(TestPhase::Done) | None => {}
                }
            });
        }
    }

    /// How the dialog arranges its rows: side by side on a desktop, stacked on a phone, and
    /// with the switch explanations written out on touch screens (they have no hover).
    #[derive(Clone, Copy)]
    struct Layout {
        stacked: bool,
        touch: bool,
    }

    impl Layout {
        fn of(ctx: &egui::Context) -> Self {
            Self {
                stacked: theme::is_narrow(ctx),
                touch: crate::touch::is_touch_device(ctx),
            }
        }

        /// A label and its control: one line, or the control below the label.
        fn row<R>(self, ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
            if self.stacked {
                ui.vertical(add).inner
            } else {
                ui.horizontal(add).inner
            }
        }

        /// The explanation as a tooltip, or as a muted line below the control on touch.
        fn explained(self, ui: &mut egui::Ui, response: egui::Response, text: &str) {
            if !self.touch {
                response.on_hover_text(text);
                return;
            }
            ui.label(egui::RichText::new(text).small().color(theme::MUTED_TEXT));
        }
    }

    /// "System default" first, then every device; a chosen device that is not connected stays
    /// selectable by name (brumm uses the default meanwhile).
    fn device_picker(
        ui: &mut egui::Ui,
        salt: &str,
        devices: Option<&Vec<brumm_audio::AudioDevice>>,
        choice: &mut Option<DeviceChoice>,
    ) {
        const SYSTEM_DEFAULT: &str = "System default";
        let connected = |chosen: &DeviceChoice| {
            devices.is_none_or(|devices| devices.iter().any(|device| device.id == chosen.id))
        };
        let selected = match choice {
            None => SYSTEM_DEFAULT.to_owned(),
            Some(chosen) if connected(chosen) => chosen.name.clone(),
            Some(chosen) => format!("{} (not connected)", chosen.name),
        };
        egui::ComboBox::from_id_salt(salt)
            .selected_text(selected)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                ui.selectable_value(choice, None, SYSTEM_DEFAULT);
                let Some(devices) = devices else {
                    ui.label(egui::RichText::new("Looking for devices…").color(theme::MUTED_TEXT));
                    return;
                };
                for device in devices {
                    let option = Some(DeviceChoice::from(device.clone()));
                    ui.selectable_value(choice, option, &device.name);
                }
            });
    }

    /// The level bar: falls smoothly, remembers clipping for a moment.
    #[derive(Default)]
    struct MeterDisplay {
        shown_db: f32,
        last_frames: u64,
        last_frame_at: Option<Instant>,
        last_clipped_frames: u64,
        clipped_at: Option<Instant>,
        drawn_at: Option<Instant>,
    }

    impl MeterDisplay {
        /// Takes `reading`'s counters as seen, so switching sources shows no clip.
        #[cfg(desktop)]
        fn rebase(&mut self, reading: MeterReading) {
            self.last_frames = reading.frames;
            self.last_clipped_frames = reading.clipped_frames;
            self.last_frame_at = None;
            self.clipped_at = None;
        }

        fn is_live(&self, reading: MeterReading) -> bool {
            reading.frames == self.last_frames
                && self
                    .last_frame_at
                    .is_some_and(|at| at.elapsed() < METER_STALE)
        }

        fn show(&mut self, ui: &mut egui::Ui, reading: MeterReading, gate_threshold: Option<f32>) {
            let now = Instant::now();
            if reading.frames != self.last_frames {
                self.last_frames = reading.frames;
                self.last_frame_at = Some(now);
            }
            if reading.clipped_frames != self.last_clipped_frames {
                self.last_clipped_frames = reading.clipped_frames;
                self.clipped_at = Some(now);
            }
            let elapsed = self
                .drawn_at
                .replace(now)
                .map_or(0.0, |at| (now - at).as_secs_f32());
            let level = if self.is_live(reading) {
                reading.level_db
            } else {
                METER_FLOOR_DB
            };
            self.shown_db = level.max(self.shown_db - METER_FALL_DB_PER_SECOND * elapsed);
            let clipping = self.clipped_at.is_some_and(|at| at.elapsed() < CLIP_SHOWN);

            ui.horizontal(|ui| {
                let lamp_room = LAMP_RADIUS * 2.0 + ui.spacing().item_spacing.x + 56.0;
                let width = (ui.available_width() - lamp_room).max(1.0);
                let (rect, response) =
                    ui.allocate_exact_size(vec2(width, METER_HEIGHT), Sense::hover());
                draw_bar(
                    ui.painter(),
                    rect,
                    self.shown_db,
                    gate_threshold,
                    reading.gate_open,
                );
                response.on_hover_text(format!("{:.0} dBFS", self.shown_db.max(METER_FLOOR_DB)));
                let (lamp, _) =
                    ui.allocate_exact_size(Vec2::splat(LAMP_RADIUS * 2.0), Sense::hover());
                let lamp_color = if clipping {
                    theme::DANGER
                } else {
                    theme::INPUT_BG
                };
                ui.painter()
                    .circle_filled(lamp.center(), LAMP_RADIUS, lamp_color);
                let text_color = if clipping {
                    theme::DANGER
                } else {
                    theme::MUTED_TEXT
                };
                ui.label(egui::RichText::new("Clipping").small().color(text_color));
            });
        }
    }

    fn meter_x(rect: Rect, db: f32) -> f32 {
        let fraction = (db - METER_FLOOR_DB) / (METER_TOP_DB - METER_FLOOR_DB);
        rect.left() + rect.width() * fraction.clamp(0.0, 1.0)
    }

    fn draw_bar(
        painter: &egui::Painter,
        rect: Rect,
        level_db: f32,
        gate_threshold: Option<f32>,
        gate_open: bool,
    ) {
        let radius = METER_HEIGHT / 2.0;
        painter.rect_filled(rect, radius, theme::INPUT_BG);
        let color = if level_db >= METER_HOT_DB {
            theme::DANGER
        } else if level_db >= METER_WARN_DB {
            METER_YELLOW
        } else {
            METER_GREEN
        };
        // A closed gate sends nothing: the bar dims.
        let color = if gate_threshold.is_some() && !gate_open {
            color.gamma_multiply(0.4)
        } else {
            color
        };
        let filled = Rect::from_min_max(rect.min, egui::pos2(meter_x(rect, level_db), rect.max.y));
        if filled.width() > 0.0 {
            painter.rect_filled(filled, radius, color);
        }
        if let Some(threshold) = gate_threshold {
            let x = meter_x(rect, threshold);
            painter.line_segment(
                [
                    egui::pos2(x, rect.top() - 3.0),
                    egui::pos2(x, rect.bottom() + 3.0),
                ],
                Stroke::new(2.0, theme::TEXT),
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const PHONE: egui::Vec2 = egui::vec2(360.0, 740.0);

        /// The dialog as a call shows it (no microphone of its own), gate slider visible.
        #[test]
        fn fits_a_phone() {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let mut sound = SoundUi::new(Controls::in_memory(SoundSettings::default()));
            sound.draft.gate = true;
            let mut window = None;
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, PHONE)),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    let layout = Layout::of(ui.ctx());
                    window = theme::dialog("Sound", ui.ctx(), DIALOG_WIDTH)
                        .show(ui.ctx(), |ui| sound.contents(ui, layout, true))
                        .map(|shown| shown.response.rect);
                });
                output.textures_delta.clear();
            }
            let window = window.expect("window shown");
            assert!(
                window.left() >= 0.0 && window.right() <= PHONE.x,
                "{window:?} off a {} px screen",
                PHONE.x
            );
        }
    }
}
