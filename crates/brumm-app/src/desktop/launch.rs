//! Starting the other half: the window starts `brumm --background` when no daemon answers,
//! the daemon starts a window from the tray or a notification. Both run the same executable,
//! detached from the parent (own process group, no console, no inherited stdio).

use std::{
    io,
    process::{Child, Command, Stdio},
};

const REAPER_THREAD: &str = "brumm-reaper";
/// The thread only blocks in `wait`.
const REAPER_STACK_BYTES: usize = 64 * 1024;

pub const BACKGROUND_FLAG: &str = "--background";
const PROFILE_FLAG: &str = "--profile";
/// Wayland: lets the new window take the focus (read by winit when it creates the window).
const ACTIVATION_TOKEN_VAR: &str = "XDG_ACTIVATION_TOKEN";

pub fn spawn_daemon(profile: &str) -> io::Result<()> {
    let mut command = detached()?;
    command.args([BACKGROUND_FLAG, PROFILE_FLAG, profile]);
    command.spawn().map(reap)
}

pub fn spawn_window(profile: &str, activation_token: Option<&str>) -> io::Result<()> {
    let mut command = detached()?;
    command.args([PROFILE_FLAG, profile]);
    match activation_token {
        Some(token) => command.env(ACTIVATION_TOKEN_VAR, token),
        // Never pass on a token this process was started with: it is used up.
        None => command.env_remove(ACTIVATION_TOKEN_VAR),
    };
    command.spawn().map(reap)
}

/// Waits for the child on a small thread, so an ended child leaves no zombie behind.
fn reap(mut child: Child) {
    let spawned = std::thread::Builder::new()
        .name(REAPER_THREAD.to_owned())
        .stack_size(REAPER_STACK_BYTES)
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(err) = spawned {
        tracing::warn!(?err, "cannot wait for the started process");
    }
}

fn detached() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Not in the terminal's foreground group: closing the terminal does not end it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    Ok(command)
}
