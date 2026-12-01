//! Touches the real system clipboard, so it only runs when asked for:
//!
//! ```text
//! cargo test -p lb-input --test clipboard -- --ignored
//! ```
//!
//! It restores the text that was there before. If the clipboard holds
//! something other than text (an image, files), the test leaves it alone and
//! does nothing.

use lb_input::clipboard;

#[test]
#[ignore = "replaces the system clipboard for a moment"]
fn text_survives_a_round_trip_through_the_system_clipboard() {
    let Some(before) = clipboard::read_text() else {
        eprintln!("the clipboard holds no text; skipping so it is not disturbed");
        return;
    };
    let count_before = clipboard::change_count();

    let sample = "lanbridge clipboard test: caf\u{e9}, \u{65e5}\u{672c}\u{8a9e}, tab\there\nsecond line \u{1F600}";
    assert!(clipboard::write_text(sample));
    let read_back = clipboard::read_text();
    let count_after = clipboard::change_count();

    // Put the user's text back before judging the result.
    assert!(clipboard::write_text(&before));

    assert_eq!(read_back.as_deref(), Some(sample));
    assert_ne!(count_before, count_after, "writing must change the counter");
    assert_eq!(clipboard::read_text().as_deref(), Some(before.as_str()));
}
