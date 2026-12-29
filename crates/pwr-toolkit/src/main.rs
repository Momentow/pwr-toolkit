use std::process::ExitCode;

const HELP: &str = "\
pwr - find out what drains this laptop's battery

  pwr top [--once]   live view, the same as pwrtop; see pwr top --help";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("top") => pwrtop::cli("pwr top", &args[1..]),
        None | Some("-h" | "--help" | "help") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Some("-V" | "--version") => {
            println!("pwr {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(_) => {
            eprintln!("pwr: unknown arguments: {}\n\n{HELP}", args.join(" "));
            ExitCode::FAILURE
        }
    }
}
