//! macOS still has the layouts its input methods type with, and they are found
//! without a list of their names.
//!
//! This only reads. It never enables, disables or selects an input source.
//!
//! macOS answers questions about input sources only on a process's main thread,
//! and the standard harness runs every test on a thread of its own, so `main`
//! stands in for the harness.

#[cfg(not(target_os = "macos"))]
fn main() {
    // The target still has to build where there is nothing to read.
}

#[cfg(target_os = "macos")]
fn main() {
    use cerebellum_macos::{
        input_method_is_enabled, input_method_layout_characters, LAYOUT_KEY_CODES, LAYOUT_STATES,
    };

    const MAXIMUM: usize = 48;
    const COMMAND: usize = 1;
    const SHIFT: usize = 2;
    const US_Q: usize = 0x0c;

    let started = std::time::Instant::now();
    let layouts = input_method_layout_characters(MAXIMUM).expect("macOS ships these layouts");
    println!(
        "{} layouts for input methods took {:?}",
        layouts.len(),
        started.elapsed()
    );
    assert!(layouts.len() > 1, "more than the US layout");
    for layout in &layouts {
        assert_eq!(layout.len(), LAYOUT_STATES * LAYOUT_KEY_CODES);
        // The key a French keyboard has its A on.
        for state in [COMMAND, COMMAND | SHIFT] {
            let typed = char::from_u32(layout[state * LAYOUT_KEY_CODES + US_Q].into());
            assert!(matches!(typed, Some('q' | 'Q')), "{typed:?}");
        }
    }
    assert_eq!(
        layouts[0][US_Q + 1],
        u16::from(b'w'),
        "the US layout is first"
    );
    // One that types another script shows that these aren't ordinary layouts.
    assert!(layouts.iter().any(|layout| layout[US_Q] > 0x7f));
    assert_eq!(input_method_layout_characters(layouts.len() - 1), None);

    let enabled = input_method_is_enabled();
    assert!(enabled.is_some(), "macOS lists the input menu");
    println!("an input method is in the input menu: {enabled:?}");

    std::thread::spawn(|| {
        assert_eq!(input_method_is_enabled(), None);
        assert_eq!(input_method_layout_characters(MAXIMUM), None);
    })
    .join()
    .expect("off the main thread there is no answer");
    println!("test the_layouts_of_input_methods_are_found_without_their_names ... ok");
}
