//! "Devices" window: this identity's linked devices, removing one, and linking a new device
//! by pasting the link it shows.

use brumm_core::api::{Command, DeviceId, DeviceView};

use crate::{
    state::AppState,
    ui::{theme, time_fmt},
};

const WINDOW_WIDTH: f32 = 420.0;

#[derive(Default)]
pub struct DevicesView {
    pub open: bool,
    pasted_link: String,
    confirm_remove: Option<DeviceId>,
}

pub fn show(
    ui: &mut egui::Ui,
    state: &AppState,
    view: &mut DevicesView,
    commands: &mut Vec<Command>,
) {
    if !view.open {
        return;
    }
    let mut open = view.open;
    theme::dialog("Your devices", ui.ctx(), WINDOW_WIDTH)
        .open(&mut open)
        .show(ui.ctx(), |ui| {
            theme::dialog_scroll(ui.ctx()).show(ui, |ui| {
                device_list(ui, state, view, commands);
                ui.separator();
                link_section(ui, view, commands);
            });
        });
    view.open = open;
}

fn device_list(
    ui: &mut egui::Ui,
    state: &AppState,
    view: &mut DevicesView,
    commands: &mut Vec<Command>,
) {
    for device in &state.devices {
        // Buttons first (from the right), so on a phone the name is what gets shortened.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                device_actions(ui, device, view, commands);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    device_name(ui, device);
                });
            });
        });
        if !device.this_device {
            ui.label(
                egui::RichText::new(last_seen_text(device.last_seen_ms))
                    .small()
                    .color(theme::MUTED_TEXT),
            );
        }
    }
}

fn last_seen_text(last_seen_ms: Option<u64>) -> String {
    match last_seen_ms {
        Some(at_ms) => format!("last seen {}", time_fmt::moment(at_ms)),
        None => "not seen yet".to_owned(),
    }
}

fn device_actions(
    ui: &mut egui::Ui,
    device: &DeviceView,
    view: &mut DevicesView,
    commands: &mut Vec<Command>,
) {
    if device.this_device {
        return;
    }
    if view.confirm_remove != Some(device.device_id) {
        if ui.button("Remove").clicked() {
            view.confirm_remove = Some(device.device_id);
        }
        return;
    }
    if ui
        .button(egui::RichText::new("Yes, remove").color(theme::DANGER))
        .clicked()
    {
        commands.push(Command::RemoveDevice {
            device_id: device.device_id,
        });
        view.confirm_remove = None;
    }
    if ui.button("Cancel").clicked() {
        view.confirm_remove = None;
    }
}

fn device_name(ui: &mut egui::Ui, device: &DeviceView) {
    ui.add(egui::Label::new(egui::RichText::new(&device.label).strong()).truncate());
    ui.label(
        egui::RichText::new(short_id(&device.device_id))
            .monospace()
            .small()
            .color(theme::MUTED_TEXT),
    );
    if device.this_device {
        ui.label(
            egui::RichText::new("this device")
                .small()
                .color(theme::ACCENT),
        );
    }
}

fn link_section(ui: &mut egui::Ui, view: &mut DevicesView, commands: &mut Vec<Command>) {
    ui.strong("Link a new device");
    ui.label(egui::RichText::new("On the new device choose “Link device” and paste its link here. It gets your contacts and your full chat history.").small().color(theme::MUTED_TEXT));
    ui.add(
        egui::TextEdit::singleline(&mut view.pasted_link)
            .hint_text("brumm://link/…")
            .desired_width(f32::INFINITY),
    );
    let can_link = view.pasted_link.trim().starts_with("brumm://link/");
    if ui
        .add_enabled(can_link, theme::primary_button("Link device"))
        .clicked()
    {
        commands.push(Command::LinkDevice {
            link: std::mem::take(&mut view.pasted_link),
        });
    }
}

fn short_id(device_id: &DeviceId) -> String {
    device_id[..3]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
