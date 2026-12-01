use super::is_trigger;
use gpui_kit::{KeyDownEvent, Keystroke};

#[test]
fn only_menu_and_shift_f10_open_object_menus() {
    for (keys, expected) in [
        ("menu", true),
        ("shift-f10", true),
        ("f10", false),
        ("ctrl-shift-f10", false),
        ("alt-menu", false),
        ("escape", false),
        ("enter", false),
    ] {
        let mut event = KeyDownEvent {
            keystroke: Keystroke::parse(keys).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert_eq!(is_trigger(&event), expected, "{keys}");
        event.is_held = true;
        assert!(!is_trigger(&event), "held {keys}");
    }
}
