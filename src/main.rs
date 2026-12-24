use std::process::ExitCode;
fn main() -> ExitCode {
    match cadvren::cli_run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cadvren: {e}");
            ExitCode::FAILURE
        }
    }
}
