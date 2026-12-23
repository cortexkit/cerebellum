/// The tool automations check for new mail with, if this build serves it.
///
/// Only a macOS build with `CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION` set does.
/// The answer comes from the dispatcher, so a test that adds the tool to what it
/// expects holds in both builds and still fails for any other extra tool.
pub fn new_mail_tool() -> Option<&'static str> {
    cerebellum::dispatchable_tool("mail_address_new")
}
