//! The build variable that names the agent allowed to drive the desktop app's
//! review copy.

#[path = "../../review_copy_driver.rs"]
mod build_input;

use build_input::{parse, KEY};

/// This test links the library as a release does, without the made-up agent
/// the library's own unit tests are built with.
#[test]
fn a_build_that_names_no_agent_lets_none_drive_the_review_copy() {
    assert_eq!(
        cerebellum::computer_capability::review_copy_driver(),
        None,
        "an ordinary build must name nobody; was {KEY} set for this one?"
    );
}

#[test]
fn only_one_well_formed_agent_id_or_nothing_is_accepted() {
    assert_eq!(parse(""), Ok(None));
    for id in ["agent_5ca1ab1e", "agent_00000000000000aa"] {
        assert_eq!(parse(id), Ok(Some(id)));
    }
    for malformed in [
        " ",
        "agent_",
        "agent_5ca1ab1",
        "agent_5CA1AB1E",
        "agent_placeholder",
        "agent_5ca1ab1e ",
        "agent_5ca1ab1e\n",
        "agent_5ca1ab1e,agent_00000000",
        "5ca1ab1e",
        "agent_000000000000000000000000000000000",
    ] {
        assert!(parse(malformed).is_err(), "{malformed:?} was accepted");
    }
}
