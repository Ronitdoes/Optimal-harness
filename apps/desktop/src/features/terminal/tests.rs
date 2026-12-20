#[cfg(windows)]
use super::pty::*;
use super::{screen::*, *};

#[test]
fn screen_parses_ansi_sgr_colors_cursor_and_osc_title() {
    let mut screen = TerminalScreen::new(40, 6);
    screen.feed(b"\x1b]0;Workspace Shell\x07");
    assert_eq!(screen.title(), "Workspace Shell");

    screen.feed(b"\x1b[32mhello\x1b[0m world\r\nline2\x08!");
    let row0 = screen.line_at(0).unwrap();
    let row1 = screen.line_at(1).unwrap();
    assert_eq!(row0[0].ch, 'h');
    assert_eq!(row0[0].fg, Some(ansi_16(2)));
    assert_eq!(row0[6].ch, 'w');
    assert_eq!(row0[6].fg, None);
    assert_eq!(
        row1.iter().take(5).map(|c| c.ch).collect::<String>(),
        "line!"
    );
}

#[test]
fn screen_supports_erase_and_scrollback_cap() {
    let mut screen = TerminalScreen::new(20, 2);
    for i in 0..(MAX_SCROLLBACK + 10) {
        screen.feed(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(screen.scrollback.len(), MAX_SCROLLBACK);
    screen.feed(b"\x1b[2J\x1b[Hfresh");
    let last = screen.line_at(screen.total_lines() - 2).unwrap();
    assert_eq!(
        last.iter().take(5).map(|c| c.ch).collect::<String>(),
        "fresh"
    );
}

#[test]
fn encodes_terminal_control_keys_and_passes_toggle_shortcut() {
    let key_evt = |key: &str, control: bool, key_char: Option<&str>| KeyDownEvent {
        keystroke: gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control,
                ..Default::default()
            },
            key: key.into(),
            key_char: key_char.map(Into::into),
        },
        is_held: false,
        prefer_character_input: false,
    };
    assert_eq!(
        encode_key(&key_evt("enter", false, None)),
        Some(b"\r".to_vec())
    );
    assert_eq!(
        encode_key(&key_evt("up", false, None)),
        Some(b"\x1b[A".to_vec())
    );
    assert_eq!(encode_key(&key_evt("c", true, None)), Some(vec![0x03]));
    assert_eq!(
        encode_key(&key_evt("a", false, Some("a"))),
        Some(b"a".to_vec())
    );
    assert_eq!(encode_key(&key_evt("`", true, None)), None);
}

#[cfg(windows)]
#[test]
fn conpty_spawns_and_echoes_command_output() {
    let (tx, rx) = mpsc::channel();
    let cwd = std::env::current_dir().unwrap();
    let mut pty = spawn_pty(&cwd, ShellKind::Cmd, 80, 12, tx).expect("spawn ConPTY");
    pty.resize(90, 15).expect("resize ConPTY");
    pty.write_input(b"echo conpty_smoke_ok\r\nexit\r\n")
        .expect("write ConPTY stdin");
    let mut collected = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(event) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
            match event {
                PtyEvent::Output(bytes) => {
                    collected.push_str(&String::from_utf8_lossy(&bytes));
                    if collected.contains("conpty_smoke_ok") {
                        break;
                    }
                }
                PtyEvent::Closed(_) => break,
            }
        }
    }
    assert!(
        collected.contains("conpty_smoke_ok"),
        "missing ConPTY echo in: {collected:?}"
    );
}
