use ferrumdb::persistence::{AofConfig, FsyncPolicy, PersistenceConfig, RecoveryPolicy};
use ferrumdb::server::{self, Engine, Server, ServerConfig, ShutdownHandle};
use ferrumdb::storage::EvictionPolicy;
use std::collections::HashSet;
use std::env;
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const HELP: &str = "Usage: ferrumdb [OPTIONS]
  --bind ADDRESS          Numeric IP address to listen on (default 127.0.0.1)
                          There is no authentication or TLS. Keep the default
                          unless something else restricts who can connect.
  --port PORT             Port 0..=65535 (default 6380, 0 selects a free port)
  --engine ENGINE         mutex (default) or dedicated
  --queue-capacity COUNT  Dedicated inbox size 1..=65536 (default 1024)
  --max-clients COUNT     Positive connection limit (default 128)
  --maxmemory SIZE        Logical key and value bytes (0 is unlimited), e.g. 64MiB
  --maxmemory-policy POLICY noeviction (default), allkeys-lru, allkeys-lfu or volatile-ttl
  --idle-timeout SECONDS  Read inactivity threshold (default 0, disabled)
  --write-timeout SECONDS Positive whole-response write deadline (default 30)
  --shutdown-grace SECONDS Positive drain window before socket closure (default 5)
  --expiry-interval-ms MS Active expiration interval (default 100, 0 disables)
  --expiry-batch-size COUNT Maximum removals per cycle, 1..=65536 (default 128)
  --appendonly yes|no     Enable append-only persistence (default no)
  --aof-file PATH         Journal path (default ferrumdb.aof in working directory)
  --appendfsync always|everysec|no File synchronization policy (default always)
  --aof-recovery strict|truncate-tail Startup recovery policy (default strict)
  --snapshot-file PATH    Enable SAVE to this filesystem path
  --restore-snapshot PATH Restore a snapshot explicitly before serving
  --interactive           Read shutdown or quit from local stdin
  --health-check IP:PORT  Send PING to a running server, exit 0 if it answers PONG
  --version               Print the version and exit
  --help                  Print this help and exit";

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Version,
    Help,
    HealthCheck(SocketAddr),
    Serve(Box<ServerConfig>, bool, PersistenceConfig),
}

fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<Action, String> {
    let mut config = ServerConfig::default();
    let mut dedicated = false;
    let mut capacity = None;
    let mut interactive = false;
    let mut seen = HashSet::new();
    let mut appendonly = false;
    let mut aof_path = None;
    let mut fsync = None;
    let mut recovery = None;
    let mut persistence = PersistenceConfig::default();
    while let Some(flag) = args.next() {
        let flag = flag.into_string().map_err(|_| "invalid option encoding")?;
        if !seen.insert(flag.clone()) {
            return Err(format!("duplicate option {flag}"));
        }
        match flag.as_str() {
            "--version" | "--help" => {
                if seen.len() != 1 || args.next().is_some() {
                    return Err(format!("{flag} must be used alone"));
                }
                return Ok(if flag == "--version" {
                    Action::Version
                } else {
                    Action::Help
                });
            }
            "--health-check" => {
                let address = args
                    .next()
                    .and_then(|s| s.into_string().ok()?.parse().ok())
                    .ok_or("--health-check requires a numeric IP:PORT")?;
                if seen.len() != 1 || args.next().is_some() {
                    return Err("--health-check must be used alone".into());
                }
                return Ok(Action::HealthCheck(address));
            }
            "--interactive" => {
                interactive = true;
                continue;
            }
            "--aof-file" | "--snapshot-file" | "--restore-snapshot" => {
                let path = args
                    .next()
                    .filter(|path| !path.is_empty() && !path.to_string_lossy().starts_with("--"))
                    .ok_or_else(|| format!("missing or invalid path for {flag}"))?;
                let path = Some(path.into());
                match flag.as_str() {
                    "--aof-file" => aof_path = path,
                    "--snapshot-file" => persistence.snapshot_file = path,
                    _ => persistence.restore_snapshot = path,
                }
                continue;
            }
            "--bind"
            | "--port"
            | "--engine"
            | "--queue-capacity"
            | "--max-clients"
            | "--maxmemory"
            | "--maxmemory-policy"
            | "--idle-timeout"
            | "--write-timeout"
            | "--shutdown-grace"
            | "--expiry-interval-ms"
            | "--expiry-batch-size"
            | "--appendonly"
            | "--appendfsync"
            | "--aof-recovery" => {}
            _ => return Err(format!("unknown option {flag}")),
        }
        let value = args
            .next()
            .and_then(|s| s.into_string().ok())
            .ok_or_else(|| format!("missing or invalid value for {flag}"))?;
        let seconds = || {
            value
                .parse::<u64>()
                .map(Duration::from_secs)
                .map_err(|_| format!("{flag} requires whole nonnegative seconds"))
        };
        match flag.as_str() {
            "--appendonly" => {
                appendonly = match value.as_str() {
                    "yes" => true,
                    "no" => false,
                    _ => return Err("--appendonly requires yes or no".into()),
                }
            }
            "--appendfsync" => {
                fsync = Some(match value.as_str() {
                    "always" => FsyncPolicy::Always,
                    "everysec" => FsyncPolicy::Everysec,
                    "no" => FsyncPolicy::No,
                    _ => return Err("--appendfsync requires always, everysec, or no".into()),
                })
            }
            "--aof-recovery" => {
                recovery = Some(match value.as_str() {
                    "strict" => RecoveryPolicy::Strict,
                    "truncate-tail" => RecoveryPolicy::TruncateTail,
                    _ => return Err("--aof-recovery requires strict or truncate-tail".into()),
                })
            }
            "--bind" => config.address.set_ip(
                value
                    .parse::<IpAddr>()
                    .map_err(|_| "--bind requires a numeric IP address")?,
            ),
            "--port" => config
                .address
                .set_port(value.parse().map_err(|_| "port must be 0..=65535")?),
            "--engine" => {
                dedicated = match value.as_str() {
                    "mutex" => false,
                    "dedicated" => true,
                    _ => return Err("engine must be mutex or dedicated".into()),
                }
            }
            "--queue-capacity" => {
                capacity = Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=server::MAX_CAPACITY).contains(n))
                        .ok_or_else(|| {
                            format!("queue capacity must be 1..={}", server::MAX_CAPACITY)
                        })?,
                )
            }
            "--maxmemory" => {
                config.maxmemory = memory_size(&value)
                    .ok_or("--maxmemory requires a nonnegative byte size (B, KiB, MiB, or GiB)")?;
            }
            "--maxmemory-policy" => {
                config.maxmemory_policy = EvictionPolicy::from_name(&value).ok_or(
                    "--maxmemory-policy requires noeviction, allkeys-lru, allkeys-lfu or volatile-ttl",
                )?;
            }
            "--max-clients" => {
                config.max_clients = value
                    .parse()
                    .map_err(|_| "max clients must be a positive integer")?
            }
            "--idle-timeout" => config.idle_timeout = seconds()?,
            "--write-timeout" => config.write_timeout = seconds()?,
            "--shutdown-grace" => config.shutdown_grace = seconds()?,
            "--expiry-interval-ms" => {
                config.expiry_interval = value
                    .parse::<u64>()
                    .map(Duration::from_millis)
                    .map_err(|_| "expiry interval requires whole nonnegative milliseconds")?;
            }
            "--expiry-batch-size" => {
                config.expiry_batch_size = value
                    .parse()
                    .map_err(|_| "expiry batch size must be 1..=65536")?;
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if dedicated {
        config.engine = Engine::Dedicated {
            queue_capacity: capacity.unwrap_or(server::DEFAULT_CAPACITY),
        };
    } else if capacity.is_some() {
        return Err("--queue-capacity requires --engine dedicated".into());
    }
    config.validate().map_err(|e| e.to_string())?;
    if !appendonly && (aof_path.is_some() || fsync.is_some() || recovery.is_some()) {
        return Err(
            "--aof-file, --appendfsync, and --aof-recovery require --appendonly yes".into(),
        );
    }
    persistence.aof = appendonly.then(|| AofConfig {
        path: aof_path.unwrap_or_else(|| "ferrumdb.aof".into()),
        policy: fsync.unwrap_or_default(),
        recovery: recovery.unwrap_or_default(),
    });
    Ok(Action::Serve(Box::new(config), interactive, persistence))
}

fn memory_size(value: &str) -> Option<usize> {
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let (number, suffix) = value.split_at(digits);
    let multiplier = match suffix.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kib" | "kb" => 1024,
        "mib" | "mb" => 1024 * 1024,
        "gib" | "gb" => 1024 * 1024 * 1024,
        _ => return None,
    };
    number.parse::<usize>().ok()?.checked_mul(multiplier)
}

fn terminal(handle: ShutdownHandle) {
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match line.trim() {
            "shutdown" | "quit" => break,
            _ => eprintln!("Type shutdown or quit to stop FerrumDB."),
        }
    }
    // EOF in explicitly interactive mode also requests a drain.
    handle.shutdown();
}

/// Drain on SIGINT, SIGTERM, SIGHUP or Windows Ctrl+C. The callback runs on an
/// ordinary thread, so it may take locks. Repeated signals change nothing.
fn stop_on_signals() -> io::Result<Arc<OnceLock<ShutdownHandle>>> {
    let target = Arc::new(OnceLock::<ShutdownHandle>::new());
    let handle = Arc::clone(&target);
    ctrlc::set_handler(move || match handle.get() {
        Some(server) => {
            server.shutdown();
        }
        None => {
            // Still recovering files. No client has been served, and recovery
            // already tolerates being killed at any point.
            eprintln!("Stopped before the server was ready.");
            std::process::exit(1);
        }
    })
    .map_err(|error| io::Error::other(format!("cannot install signal handler: {error}")))?;
    Ok(target)
}

fn health_check(address: SocketAddr) -> io::Result<()> {
    const LIMIT: Duration = Duration::from_secs(2);
    let began = Instant::now();
    let mut stream = TcpStream::connect_timeout(&address, LIMIT)?;
    stream.set_write_timeout(Some(LIMIT))?;
    stream.write_all(b"*1\r\n$4\r\nPING\r\n")?;
    let mut reply = [0; 7];
    let mut filled = 0;
    while filled < reply.len() {
        // Bound the whole reply rather than each read.
        let left = LIMIT.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut reply[filled..])? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            count => filled += count,
        }
    }
    if &reply != b"+PONG\r\n" {
        return Err(io::Error::other("unexpected reply to PING"));
    }
    Ok(())
}

fn run(config: ServerConfig, interactive: bool, persistence: PersistenceConfig) -> io::Result<()> {
    let signals = stop_on_signals()?;
    let server = Server::bind_with_persistence(config, persistence)?;
    let _ = signals.set(server.shutdown_handle());
    let address = server.local_addr()?;
    println!("Listening on {address}");
    if !address.ip().is_loopback() {
        eprintln!(
            "WARNING: {address} accepts connections from other machines. FerrumDB has no \
             authentication or TLS. Never expose it to an untrusted network."
        );
    }
    if interactive {
        let handle = server.shutdown_handle();
        // Never join a blocked terminal read on a fatal server error.
        std::thread::Builder::new()
            .name("ferrumdb-terminal".into())
            .spawn(move || terminal(handle))?;
    }
    let outcome = server.run()?;
    let c = outcome.clients;
    let status = if outcome.worker_panics != 0 {
        "worker-failure"
    } else if outcome.grace_expired {
        "grace-expired"
    } else {
        "graceful"
    };
    println!(
        "Shutdown {status} active={} peak={} accepted={} admitted={} rejected={} shutdown_rejections={} closed={} idle={} write_timeouts={} spawn_failures={} forced={} joined={} panics={}",
        c.active,
        c.peak,
        c.accepted,
        c.admitted,
        c.rejected,
        c.shutdown_rejections,
        c.closed,
        c.idle_disconnects,
        c.write_timeouts,
        c.worker_creation_failures,
        outcome.forced_sockets,
        outcome.workers_joined,
        outcome.worker_panics
    );
    if outcome.worker_panics != 0 {
        return Err(io::Error::other("client worker panicked"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let action = match parse(env::args_os().skip(1)) {
        Ok(action) => action,
        Err(error) => {
            eprintln!("{error}\n{HELP}");
            return ExitCode::FAILURE;
        }
    };
    if action == Action::Help {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if let Action::HealthCheck(address) = action {
        return match health_check(address) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Unhealthy: {address}: {error}");
                ExitCode::FAILURE
            }
        };
    }
    println!("FerrumDB v{}", env!("CARGO_PKG_VERSION"));
    if let Action::Serve(config, interactive, persistence) = action
        && let Err(error) = run(*config, interactive, persistence)
    {
        eprintln!("Server error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    fn action(s: &str) -> Result<Action, String> {
        parse(s.split_whitespace().map(Into::into))
    }

    fn options(s: &str) -> Result<Option<(u16, Engine)>, String> {
        match action(s)? {
            Action::Serve(config, _, _) => Ok(Some((config.address.port(), config.engine))),
            _ => Ok(None),
        }
    }

    #[test]
    fn bind_address_is_explicit_numeric_and_defaults_to_loopback() {
        let address = |s: &str| match action(s) {
            Ok(Action::Serve(config, _, _)) => config.address.to_string(),
            other => panic!("{other:?}"),
        };
        assert_eq!(address(""), "127.0.0.1:6380");
        assert_eq!(address("--port 7000"), "127.0.0.1:7000");
        assert_eq!(address("--bind 0.0.0.0"), "0.0.0.0:6380");
        assert_eq!(address("--port 7000 --bind ::1"), "[::1]:7000");
        for bad in ["localhost", "0.0.0.0:6380", "1.2.3", "*"] {
            assert!(action(&format!("--bind {bad}")).is_err());
        }
        assert!(action("--bind").is_err());
        assert!(action("--bind 127.0.0.1 --bind 0.0.0.0").is_err());
        assert_eq!(
            action("--health-check 127.0.0.1:6380"),
            Ok(Action::HealthCheck(([127, 0, 0, 1], 6380).into()))
        );
        for bad in [
            "--health-check",
            "--health-check 6380",
            "--health-check localhost:6380",
            "--health-check 127.0.0.1:6380 --port 1",
            "--port 1 --health-check 127.0.0.1:6380",
        ] {
            assert!(action(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lifecycle_options_and_help() {
        assert_eq!(action("--help"), Ok(Action::Help));
        assert_eq!(action("--version"), Ok(Action::Version));
        let Ok(Action::Serve(c, true, _)) = action(
            "--max-clients 3 --write-timeout 2 --idle-timeout 0 --interactive --shutdown-grace 1",
        ) else {
            panic!()
        };
        assert_eq!(c.max_clients, 3);
        assert!(c.idle_timeout.is_zero());
        assert_eq!(c.write_timeout, Duration::from_secs(2));
        assert_eq!(c.shutdown_grace, Duration::from_secs(1));
        for arg in [
            "--max-clients 0",
            "--max-clients -3",
            "--max-clients 18446744073709551616",
            "--idle-timeout -1",
            "--idle-timeout 1.5",
            "--idle-timeout 18446744073709551615",
            "--write-timeout 0",
            "--write-timeout -5",
            "--shutdown-grace 0",
            "--shutdown-grace -1",
            "--shutdown-grace 18446744073709551616",
            "--interactive --interactive",
            "--help --port 1",
            "--bogus",
        ] {
            assert!(action(arg).is_err(), "{arg}");
        }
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
    fn expiry_options_validate_and_zero_interval_disables_maintenance() {
        let Action::Serve(defaults, _, _) = action("").unwrap() else {
            panic!("expected server")
        };
        assert_eq!(defaults.expiry_interval, Duration::from_millis(100));
        assert_eq!(defaults.expiry_batch_size, 128);
        let Action::Serve(config, _, _) =
            action("--expiry-batch-size 2 --expiry-interval-ms 0").unwrap()
        else {
            panic!("expected server")
        };
        assert!(config.expiry_interval.is_zero());
        assert_eq!(config.expiry_batch_size, 2);
        for bad in [
            "--expiry-interval-ms",
            "--expiry-interval-ms -1",
            "--expiry-interval-ms 1.5",
            "--expiry-interval-ms 18446744073709551616",
            "--expiry-batch-size 0",
            "--expiry-batch-size 65537",
            "--expiry-batch-size xyz",
            "--expiry-batch-size 4 --expiry-batch-size 2",
        ] {
            assert!(action(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn everysec_and_tail_repair_can_be_selected_independently() {
        let Action::Serve(
            _,
            _,
            PersistenceConfig {
                aof: Some(options), ..
            },
        ) = action("--appendonly yes --appendfsync everysec --aof-recovery truncate-tail").unwrap()
        else {
            panic!("expected AOF configuration")
        };
        assert_eq!(options.policy, FsyncPolicy::Everysec);
        assert_eq!(options.recovery, RecoveryPolicy::TruncateTail);
    }

    #[test]
    fn aof_options_are_opt_in_and_validate_policy_and_path() {
        assert!(matches!(
            action("").unwrap(),
            Action::Serve(_, _, PersistenceConfig { aof: None, .. })
        ));
        let Action::Serve(
            _,
            _,
            PersistenceConfig {
                aof: Some(defaults),
                ..
            },
        ) = action("--appendonly yes").unwrap()
        else {
            panic!("expected AOF configuration");
        };
        assert_eq!(defaults.path, std::path::Path::new("ferrumdb.aof"));
        assert_eq!(defaults.policy, FsyncPolicy::Always);
        assert_eq!(defaults.recovery, RecoveryPolicy::Strict);
        let Action::Serve(
            _,
            _,
            PersistenceConfig {
                aof: Some(options), ..
            },
        ) = action("--appendfsync no --aof-file data.aof --appendonly yes").unwrap()
        else {
            panic!("expected AOF configuration")
        };
        assert_eq!(options.path, std::path::Path::new("data.aof"));
        assert_eq!(options.policy, FsyncPolicy::No);
        for bad in [
            "--appendonly true",
            "--aof-file sample.aof",
            "--appendfsync no",
            "--appendonly no --aof-file sample.aof",
            "--appendonly yes --aof-file",
            "--appendonly yes --aof-file --interactive",
            "--appendonly yes --appendfsync sometimes",
            "--appendonly yes --aof-recovery salvage",
            "--aof-recovery truncate-tail",
            "--appendonly yes --aof-recovery strict --aof-recovery truncate-tail",
            "--appendonly yes --appendonly no",
        ] {
            assert!(action(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn memory_budget_options_accept_binary_units_and_validate_policy() {
        for (args, expected) in [
            ("", 0),
            ("--maxmemory 0 --maxmemory-policy noeviction", 0),
            ("--maxmemory 42", 42),
            ("--maxmemory 19B", 19),
            ("--maxmemory 12KiB", 12 * 1024),
            ("--maxmemory 64mb", 64 * 1024 * 1024),
            (
                "--maxmemory 1GiB --maxmemory-policy NOEVICTION",
                1024 * 1024 * 1024,
            ),
        ] {
            let Action::Serve(config, _, _) = action(args).unwrap() else {
                panic!("expected server")
            };
            assert_eq!(config.maxmemory, expected);
        }
        for args in [
            "--maxmemory",
            "--maxmemory -1",
            "--maxmemory +1",
            "--maxmemory 5.5GiB",
            "--maxmemory 5TB",
            "--maxmemory B",
            "--maxmemory-policy",
            "--maxmemory-policy volatile-lru",
            "--maxmemory-policy lru",
            "--maxmemory-policy allkeys-lru --maxmemory-policy allkeys-lfu",
            "--maxmemory 1 --maxmemory 2",
            "--maxmemory 184467440737095516160",
        ] {
            assert!(action(args).is_err(), "{args}");
        }
        for policy in EvictionPolicy::ALL {
            for name in [policy.name().to_owned(), policy.name().to_uppercase()] {
                let args = format!("--maxmemory 1 --maxmemory-policy {name}");
                let Action::Serve(config, _, _) = action(&args).unwrap() else {
                    panic!("expected server")
                };
                assert_eq!(config.maxmemory_policy, policy);
            }
        }
        let overflow = format!("--maxmemory {}KiB", usize::MAX);
        assert!(action(&overflow).is_err());
    }

    #[test]
    fn snapshot_paths_are_independent_and_do_not_enable_aof() {
        let Action::Serve(_, _, persistence) =
            action("--restore-snapshot input.snap --snapshot-file output.snap").unwrap()
        else {
            panic!("expected server configuration")
        };
        assert_eq!(
            persistence.restore_snapshot.unwrap(),
            std::path::Path::new("input.snap")
        );
        assert_eq!(
            persistence.snapshot_file.unwrap(),
            std::path::Path::new("output.snap")
        );
        assert!(persistence.aof.is_none());
        for bad in [
            "--snapshot-file",
            "--restore-snapshot --interactive",
            "--snapshot-file a.snap --snapshot-file b.snap",
        ] {
            assert!(action(bad).is_err(), "{bad}");
        }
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
