use std::env;
use std::process::ExitCode;

use ferrumdb::server;

const ADDRESS: &str = "127.0.0.1:6380";

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let version_only = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--version" => true,
        _ => {
            eprintln!("Usage: ferrumdb [--version]");
            return ExitCode::FAILURE;
        }
    };

    println!("FerrumDB v{}", env!("CARGO_PKG_VERSION"));
    if version_only {
        return ExitCode::SUCCESS;
    }

    let listener = match server::bind(ADDRESS) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Startup error: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Listening on {ADDRESS}");

    match server::serve(listener.incoming()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Listener error: {error}");
            ExitCode::FAILURE
        }
    }
}
