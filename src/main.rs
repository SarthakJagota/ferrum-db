use std::env;
use std::process::ExitCode;

use ferrumdb::server;

const DEFAULT_PORT: u16 = 6380;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let port = match (args.next(), args.next(), args.next()) {
        (None, None, None) => Some(DEFAULT_PORT),
        (Some(flag), None, None) if flag == "--version" => {
            println!("FerrumDB v{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        (Some(flag), Some(value), None) if flag == "--port" => {
            value.to_str().and_then(|s| s.parse::<u16>().ok())
        }
        _ => None,
    };
    let Some(port) = port else {
        eprintln!("Usage: ferrumdb [--version | --port PORT]");
        return ExitCode::FAILURE;
    };

    println!("FerrumDB v{}", env!("CARGO_PKG_VERSION"));
    let listener = match server::bind(&format!("127.0.0.1:{port}")) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Startup error: {error}");
            return ExitCode::FAILURE;
        }
    };
    match listener.local_addr() {
        Ok(address) => println!("Listening on {address}"),
        Err(error) => {
            eprintln!("Cannot determine listening address: {error}");
            return ExitCode::FAILURE;
        }
    }

    match server::serve(listener.incoming()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Listener error: {error}");
            ExitCode::FAILURE
        }
    }
}
