//! Link the Mac programs and their tests with the same initial signature.

/// Apple's linker signs ad hoc by default on Apple silicon, but not on Intel.
/// The test launcher checks both ends of a connection by signature. The release
/// packer replaces this signature with the developer's; it is not proof of a
/// trusted publisher.
pub fn sign_on_intel() {
    if std::env::var("TARGET").as_deref() == Ok("x86_64-apple-darwin") {
        println!("cargo:rustc-link-arg=-Wl,-adhoc_codesign");
    }
}
