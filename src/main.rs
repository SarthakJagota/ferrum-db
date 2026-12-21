use std::env;
use std::process::ExitCode;

use ferrumdb::server;

const DEFAULT_PORT: u16 = 6380;

fn parse(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<Option<(u16, server::Engine)>, String> {
    let mut port = None;
    let mut engine = None;
    let mut capacity = None;
    while let Some(flag) = args.next() {
        if flag == "--version" {
            if port.is_none() && engine.is_none() && capacity.is_none() && args.next().is_none() {
                return Ok(None);
            }
            return Err("--version must be used alone".into());
        }
        let value = args
            .next()
            .and_then(|s| s.into_string().ok())
            .ok_or_else(|| format!("missing or invalid value for {}", flag.to_string_lossy()))?;
        match flag.to_str() {
            Some("--port") if port.is_none() => {
                port = Some(value.parse::<u16>().map_err(|_| "port must be 0..=65535")?);
            }
            Some("--engine") if engine.is_none() => {
                engine = Some(match value.as_str() {
                    "mutex" => false,
                    "dedicated" => true,
                    _ => return Err("engine must be mutex or dedicated".into()),
                });
            }
            Some("--queue-capacity") if capacity.is_none() => {
                capacity = Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=server::MAX_CAPACITY).contains(n))
                        .ok_or_else(|| {
                            format!("queue capacity must be 1..={}", server::MAX_CAPACITY)
                        })?,
                );
            }
            _ => {
                return Err(format!(
                    "unknown or duplicate option {}",
                    flag.to_string_lossy()
                ));
            }
        }
    }
    let engine = match engine {
        Some(true) => server::Engine::Dedicated {
            queue_capacity: capacity.unwrap_or(server::DEFAULT_CAPACITY),
        },
        _ if capacity.is_some() => {
            return Err("--queue-capacity requires --engine dedicated".into());
        }
        _ => server::Engine::Mutex,
    };
    Ok(Some((port.unwrap_or(DEFAULT_PORT), engine)))
}

fn main() -> ExitCode {
    let (port, engine) = match parse(env::args_os().skip(1)) {
        Ok(None) => {
            println!("FerrumDB v{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(Some(config)) => config,
        Err(error) => {
            eprintln!(
                "{error}\nUsage: ferrumdb [--version | [--port PORT] [--engine mutex|dedicated] [--queue-capacity COUNT]]"
            );
            return ExitCode::FAILURE;
        }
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

    match server::serve_with_engine(listener.incoming(), engine) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Server error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use server::Engine;

    fn options(s: &str) -> Result<Option<(u16, Engine)>, String> {
        parse(s.split_whitespace().map(Into::into))
    }

    #[test]
    fn defaults_and_explicit_selection() {
        assert_eq!(options(""), Ok(Some((6380, Engine::Mutex))));
        assert_eq!(
            options("--engine mutex --port 0"),
            Ok(Some((0, Engine::Mutex)))
        );
        assert_eq!(
            options("--engine dedicated"),
            Ok(Some((
                6380,
                Engine::Dedicated {
                    queue_capacity: 1024
                }
            )))
        );
        assert_eq!(
            options("--queue-capacity 1 --port 65535 --engine dedicated"),
            Ok(Some((65535, Engine::Dedicated { queue_capacity: 1 })))
        );
        assert_eq!(options("--version"), Ok(None));
    }

    #[test]
    fn rejects_conflicting_unknown_and_out_of_range_options() {
        for s in [
            "--port 65536",
            "--version --port 1",
            "--engine",
            "--engine unknown",
            "--engine mutex --queue-capacity 2",
            "--queue-capacity 1",
            "--engine dedicated --queue-capacity 0",
            "--engine dedicated --queue-capacity 65537",
            "--engine dedicated --queue-capacity abc",
            "--port 1 --port 2",
            "--engine mutex --engine dedicated",
            "--unknown 5",
        ] {
            assert!(options(s).is_err(), "{s}");
        }
    }
}
