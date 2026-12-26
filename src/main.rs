use std::process::ExitCode;
fn main() -> ExitCode {
    match cadvren::cli_run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cadvren: {e}");
            match cadvren::system::interrupted_signal() {
                2 => ExitCode::from(130),
                15 => ExitCode::from(143),
                _ => ExitCode::FAILURE,
            }
        }
    }
}
