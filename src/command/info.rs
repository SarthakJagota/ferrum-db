//! Format only the supported INFO sections. Never echo client-supplied names.

use std::fmt::{self, Write};
use std::time::Instant;

use super::MAX_STRING_SIZE;
use crate::protocol::Frame;
use crate::runtime::Runtime;
use crate::storage::{StorageStats, Store};

#[derive(Default)]
struct Sections {
    server: bool,
    clients: bool,
    memory: bool,
    stats: bool,
    keyspace: bool,
    persistence: bool,
}

impl Sections {
    const ALL: Self = Self {
        server: true,
        clients: true,
        memory: true,
        stats: true,
        keyspace: true,
        persistence: true,
    };

    fn select(args: &[Frame]) -> Self {
        if args.is_empty() {
            return Self::ALL;
        }
        let mut selected = Self::default();
        // The dispatcher has validated every argument, including those after ALL.
        for arg in args {
            let Frame::BulkString(name) = arg else {
                continue;
            };
            if name.eq_ignore_ascii_case(b"ALL")
                || name.eq_ignore_ascii_case(b"DEFAULT")
                || name.eq_ignore_ascii_case(b"EVERYTHING")
            {
                return Self::ALL;
            } else if name.eq_ignore_ascii_case(b"SERVER") {
                selected.server = true;
            } else if name.eq_ignore_ascii_case(b"CLIENTS") {
                selected.clients = true;
            } else if name.eq_ignore_ascii_case(b"MEMORY") {
                selected.memory = true;
            } else if name.eq_ignore_ascii_case(b"STATS") {
                selected.stats = true;
            } else if name.eq_ignore_ascii_case(b"KEYSPACE") {
                selected.keyspace = true;
            } else if name.eq_ignore_ascii_case(b"PERSISTENCE") {
                selected.persistence = true;
            }
        }
        selected
    }
}

pub(super) fn execute(args: &[Frame], store: &Store, runtime: Option<&Runtime>) -> Frame {
    let mut output = String::new();
    let sections = Sections::select(args);
    if render(&mut output, sections, store.stats(), runtime).is_err() {
        return Frame::Error("ERR could not format INFO".into());
    }
    Frame::BulkString(output.into_bytes())
}

fn heading(out: &mut String, name: &str) -> fmt::Result {
    if !out.is_empty() {
        out.push_str("\r\n");
    }
    write!(out, "# {name}\r\n")
}

fn render(
    out: &mut String,
    sections: Sections,
    storage: StorageStats,
    runtime: Option<&Runtime>,
) -> fmt::Result {
    let clients = runtime.map(|live| live.lifecycle.clients());
    if sections.server {
        heading(out, "Server")?;
        write!(out, "ferrumdb_version:{}\r\n", env!("CARGO_PKG_VERSION"))?;
        if let Some(live) = runtime {
            let seconds = live.uptime(Instant::now());
            write!(
                out,
                "uptime_in_seconds:{seconds}\r\nuptime_in_days:{}\r\n",
                seconds / 86_400
            )?;
            if let Some(port) = clients.and_then(|c| c.port) {
                write!(out, "tcp_port:{port}\r\n")?;
            }
        }
        write!(
            out,
            "arch_bits:{}\r\nos:{}\r\n",
            usize::BITS,
            std::env::consts::OS
        )?;
    }
    if sections.clients
        && let Some(c) = clients
    {
        heading(out, "Clients")?;
        write!(
            out,
            "connected_clients:{}\r\nmaxclients:{}\r\nferrumdb_peak_clients:{}\r\n",
            c.active, c.max_clients, c.peak
        )?;
        for (name, value) in [
            ("accepted_connections", c.accepted),
            ("admitted_connections", c.admitted),
            ("rejected_connections", c.rejected),
            ("shutdown_rejections", c.shutdown_rejections),
            ("closed_connections", c.closed),
            ("normal_closes", c.normal_closes),
            ("idle_disconnects", c.idle_disconnects),
            ("worker_creation_failures", c.worker_creation_failures),
            ("write_timeouts", c.write_timeouts),
        ] {
            write!(out, "ferrumdb_{name}:{value}\r\n")?;
        }
    }
    if sections.memory {
        heading(out, "Memory")?;
        write!(
            out,
            concat!(
                "maxmemory:{}\r\n",
                "maxmemory_policy:{}\r\n",
                "ferrumdb_accounted_memory_bytes:{}\r\n",
                "ferrumdb_available_memory_bytes:{}\r\n",
                "ferrumdb_memory_over_budget:{}\r\n",
                "ferrumdb_memory_rejections:{}\r\n",
            ),
            storage.maxmemory,
            storage.maxmemory_policy.name(),
            storage.dataset_bytes(),
            storage.available_memory_bytes(),
            u8::from(storage.memory_over_budget()),
            storage.memory_rejections,
        )?;
        for (metric, bytes) in [
            ("key", storage.key_bytes),
            ("value", storage.value_bytes),
            ("dataset", storage.dataset_bytes()),
            ("key_capacity", storage.key_capacity_bytes),
            ("value_capacity", storage.value_capacity_bytes),
            ("buffer_capacity", storage.buffer_capacity_bytes()),
            ("peak_dataset", storage.peak_dataset_bytes),
            ("max_string", MAX_STRING_SIZE),
        ] {
            write!(
                out,
                "ferrumdb_{metric}_bytes:{bytes}\r\nferrumdb_{metric}_human:"
            )?;
            human_bytes(out, bytes)?;
        }
    }
    if sections.stats {
        heading(out, "Stats")?;
        if let (Some(live), Some(c)) = (runtime, clients) {
            write!(out, "total_connections_received:{}\r\n", c.accepted)?;
            write!(out, "total_commands_processed:{}\r\n", live.processed)?;
            write!(out, "ferrumdb_commands_succeeded:{}\r\n", live.succeeded)?;
            write!(out, "ferrumdb_command_errors:{}\r\n", live.command_errors)?;
            write!(out, "ferrumdb_protocol_errors:{}\r\n", live.protocol_errors)?;
        }
        write!(
            out,
            "ferrumdb_memory_rejections:{}\r\nferrumdb_memory_pressure_expirations:{}\r\n",
            storage.memory_rejections, storage.memory_pressure_expirations,
        )?;
        let mutations = storage
            .successful_writes
            .saturating_add(storage.successful_deletions);
        write!(out, "ferrumdb_successful_mutations:{mutations}\r\n")?;
        write!(
            out,
            "ferrumdb_successful_writes:{}\r\n",
            storage.successful_writes
        )?;
        write!(
            out,
            "ferrumdb_successful_deletions:{}\r\n",
            storage.successful_deletions
        )?;
        write!(
            out,
            "ferrumdb_failed_mutations:{}\r\n",
            storage.failed_mutations
        )?;
        write!(
            out,
            "ferrumdb_rejected_conditional_writes:{}\r\n",
            storage.rejected_conditional_writes
        )?;
        write!(out, "expired_keys:{}\r\n", storage.expired_keys)?;
        for (name, count) in [
            ("active_expirations", storage.active_expirations),
            ("expiration_cycles", storage.expiration_cycles),
            ("expiration_clock_errors", storage.expiration_clock_errors),
        ] {
            write!(out, "ferrumdb_{name}:{count}\r\n")?;
        }
        write!(
            out,
            "ferrumdb_expiration_index_entries:{}\r\n",
            storage.expiration_index_entries
        )?;
        write!(
            out,
            "ferrumdb_expiration_index_key_capacity_bytes:{}\r\n",
            storage.expiration_index_key_capacity_bytes
        )?;
        write!(
            out,
            "ferrumdb_lazy_expirations:{}\r\n",
            storage.lazy_expirations
        )?;
        write!(out, "ferrumdb_volatile_keys:{}\r\n", storage.volatile_keys)?;
        write!(
            out,
            "ferrumdb_persistent_keys:{}\r\n",
            storage.persistent_keys()
        )?;
        write!(
            out,
            concat!(
                "evicted_keys:{}\r\n",
                "ferrumdb_eviction_index_entries:{}\r\n",
                "ferrumdb_eviction_index_key_capacity_bytes:{}\r\n",
            ),
            storage.evicted_keys,
            storage.eviction_index_entries,
            storage.eviction_index_key_capacity_bytes,
        )?;
    }
    if sections.keyspace {
        heading(out, "Keyspace")?;
        if storage.key_count != 0 {
            write!(
                out,
                "db0:keys={},expires={}{}\r\n",
                storage.key_count,
                storage.volatile_keys,
                if storage.volatile_keys == 0 {
                    ",avg_ttl=0"
                } else {
                    ""
                }
            )?;
        }
    }
    if sections.persistence {
        let stats = runtime.map(|live| live.persistence).unwrap_or_default();
        heading(out, "Persistence")?;
        write!(
            out,
            "aof_enabled:{}\r\naof_current_size:{}\r\naof_last_write_status:{}\r\n",
            u8::from(stats.policy.is_some()),
            stats.size,
            if stats.failed {
                "err"
            } else if stats.policy.is_some() {
                "ok"
            } else {
                "n/a"
            }
        )?;
        write!(
            out,
            "ferrumdb_aof_fsync_policy:{}\r\nferrumdb_aof_last_sync_status:{}\r\n",
            stats.policy.map_or("disabled", |policy| policy.name()),
            crate::persistence::status(stats.last_sync_ok)
        )?;
        for (name, count) in [
            ("records_written", stats.records_written),
            ("current_file_records", stats.current_file_records),
            ("write_errors", stats.write_errors),
            ("sync_count", stats.sync_count),
            ("sync_errors", stats.sync_errors),
            ("sync_micros_total", stats.sync_micros),
            ("unsynced_records", stats.unsynced_records),
            ("replayed_records", stats.replayed_records),
            ("replay_duration_us", stats.replay_micros),
            ("repaired_bytes", stats.repaired_bytes),
            ("recovery_expirations", stats.recovery_expirations),
            ("recovery_records", stats.recovery_records),
        ] {
            write!(out, "ferrumdb_aof_{name}:{count}\r\n")?;
        }
        let snapshots = runtime.map(|live| live.snapshots).unwrap_or_default();
        write!(
            out,
            concat!(
                "ferrumdb_snapshot_count:{}\r\n",
                "ferrumdb_snapshot_last_status:{}\r\n",
                "ferrumdb_snapshot_last_duration_ms:{}\r\n",
                "ferrumdb_snapshot_last_size_bytes:{}\r\n",
                "ferrumdb_snapshot_restore_duration_us:{}\r\n",
                "ferrumdb_aof_compaction_count:{}\r\n",
                "ferrumdb_aof_compaction_last_status:{}\r\n",
                "ferrumdb_aof_compaction_last_duration_ms:{}\r\n",
                "ferrumdb_aof_compaction_before_bytes:{}\r\n",
                "ferrumdb_aof_compaction_after_bytes:{}\r\n",
            ),
            snapshots.count,
            crate::persistence::status(snapshots.last_ok),
            snapshots.duration_ms,
            snapshots.size,
            runtime.map_or(0, |live| live.snapshot_restore_micros),
            stats.compaction.count,
            crate::persistence::status(stats.compaction.last_ok),
            stats.compaction.duration_ms,
            stats.compaction_before_bytes,
            stats.compaction.size,
        )?;
    }
    Ok(())
}

// Keep exact byte fields separate from these rounded display values.
fn human_bytes(out: &mut String, bytes: usize) -> fmt::Result {
    if bytes < 1024 {
        return write!(out, "{bytes} B\r\n");
    }
    let mut amount = bytes as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        amount /= 1024.0;
        if amount < 1024.0 {
            return write!(out, "{amount:.2} {unit}\r\n");
        }
    }
    write!(out, "{bytes} B\r\n")
}
