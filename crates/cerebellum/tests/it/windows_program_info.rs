//! Windows shows people the name inside a program's file, and nobody notices when
//! the build stops putting it there.

use cortexkit_windows_program_info::{check_program, module_name, Program};

#[test]
fn windows_shows_the_programs_name_version_and_icon() {
    let shown = check_program(
        env!("CARGO_BIN_EXE_ck-cerebellum").as_ref(),
        &Program {
            file: "ck-cerebellum",
            description: module_name("cerebellum"),
            version: env!("CARGO_PKG_VERSION"),
        },
    );
    shown.unwrap_or_else(|wrong| panic!("{wrong}"));
}
