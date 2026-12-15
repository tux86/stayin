//! The desktop around the terminal: clipboard, browser, notifications.
//!
//! All best-effort. None of these is worth failing a command over, so each
//! reports at most whether it worked.

use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};

use base64::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Other
        }
    }
}

type Tool = (&'static str, &'static [&'static str]);

/// Clipboard helpers in preference order.
///
/// Linux needs several: `xclip` only works under X11, so Wayland desktops
/// (`wl-copy`) and WSL (`clip.exe`) would otherwise silently fail. The tool
/// matching the active display server goes first, the rest stay as fallbacks.
pub fn clipboard_tools(platform: Platform, wayland: bool) -> Vec<Tool> {
    const WAYLAND: Tool = ("wl-copy", &[]);
    const XCLIP: Tool = ("xclip", &["-selection", "clipboard"]);
    const XSEL: Tool = ("xsel", &["--clipboard", "--input"]);
    match platform {
        Platform::MacOs => vec![("pbcopy", &[])],
        Platform::Windows => vec![("clip", &[])],
        Platform::Other if wayland => vec![WAYLAND, XCLIP, XSEL, ("clip.exe", &[])],
        Platform::Other => vec![XCLIP, XSEL, WAYLAND, ("clip.exe", &[])],
    }
}

fn pipe_to((program, args): Tool, text: &str) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
}

/// The OSC 52 sequence that asks the terminal itself to copy `text`.
///
/// tmux swallows unknown escapes, so inside it the sequence is wrapped in a
/// DCS passthrough with the inner escapes doubled.
pub fn osc52(text: &str, inside_tmux: bool) -> String {
    let payload = base64::engine::general_purpose::STANDARD.encode(text);
    let sequence = format!("\x1b]52;c;{payload}\x07");
    if inside_tmux {
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    }
}

/// Copy text to the clipboard, trying every mechanism this machine has.
///
/// The terminal itself (OSC 52) is the last resort and the only thing that
/// reaches the *local* clipboard over SSH. Many terminals ignore it and there
/// is no way to tell, so it counts as a best-effort success.
pub fn copy_to_clipboard(text: &str) -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    if clipboard_tools(Platform::current(), wayland)
        .into_iter()
        .any(|tool| pipe_to(tool, text))
    {
        return true;
    }
    let mut stdout = std::io::stdout();
    stdout.is_terminal()
        && stdout
            .write_all(osc52(text, std::env::var_os("TMUX").is_some()).as_bytes())
            .is_ok()
        && stdout.flush().is_ok()
}

/// Run a helper without waiting for it and without leaving a zombie behind.
fn detach(mut command: Command) {
    if let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

pub fn open_browser(url: &str) {
    // The demo's URLs lead nowhere; opening them would only confuse.
    if crate::app::demo_mode() {
        return;
    }
    let mut command = match Platform::current() {
        Platform::MacOs => Command::new("open"),
        Platform::Windows => {
            let mut command = Command::new("cmd");
            command.args(["/C", "start", ""]);
            command
        }
        Platform::Other => Command::new("xdg-open"),
    };
    command.arg(url);
    detach(command);
}

/// Both values end up inside an AppleScript string literal, so backslashes and
/// quotes are escaped: a session name containing either would otherwise break
/// the script, or inject into it.
pub fn applescript_notification(title: &str, message: &str) -> String {
    let escape = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "display notification \"{}\" with title \"{}\"",
        escape(message),
        escape(title)
    )
}

pub fn notify(title: &str, message: &str) {
    match Platform::current() {
        Platform::MacOs => {
            let mut command = Command::new("osascript");
            command.args(["-e", &applescript_notification(title, message)]);
            detach(command);
        }
        Platform::Other => {
            let mut command = Command::new("notify-send");
            command.args([title, message]);
            detach(command);
        }
        Platform::Windows => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clipboard_tool_for_the_active_display_server_goes_first() {
        let first = |platform, wayland| clipboard_tools(platform, wayland)[0].0;
        assert_eq!(first(Platform::MacOs, false), "pbcopy");
        assert_eq!(first(Platform::Windows, false), "clip");
        assert_eq!(first(Platform::Other, true), "wl-copy");
        assert_eq!(first(Platform::Other, false), "xclip");
        assert_eq!(
            clipboard_tools(Platform::Other, false).last().unwrap().0,
            "clip.exe"
        );
    }

    #[test]
    fn osc52_carries_base64_and_is_wrapped_for_tmux() {
        assert_eq!(osc52("hi", false), "\x1b]52;c;aGk=\x07");
        assert_eq!(osc52("hi", true), "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\");
    }

    #[test]
    fn notification_text_cannot_break_out_of_the_script() {
        assert_eq!(
            applescript_notification("stayin", r#"a "quoted" \ name"#),
            r#"display notification "a \"quoted\" \\ name" with title "stayin""#
        );
    }
}
