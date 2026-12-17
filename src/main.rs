use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut stdout = io::stdout();
    let code = lyn::cli::run(&args, &mut stdout);
    ExitCode::from(code)
}
