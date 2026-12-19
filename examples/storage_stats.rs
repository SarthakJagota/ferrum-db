//! Run with cargo run --example storage_stats.
use ferrumdb::storage::{StorageError, Store, Value};

fn row(operation: &str, store: &Store) {
    let s = store.stats();
    println!(
        "{operation:<18} {:>4} {:>6} {:>8} {:>8} {:>9} {:>6} {:>6}",
        s.key_count,
        s.key_bytes,
        s.value_bytes,
        s.dataset_bytes(),
        s.buffer_capacity_bytes(),
        s.spare_capacity_bytes(),
        s.peak_dataset_bytes,
    );
}

fn main() -> Result<(), StorageError> {
    let mut store = Store::new();
    println!("Key count and storage sizes in bytes");
    println!(
        "{:<18} {:>4} {:>6} {:>8} {:>8} {:>9} {:>6} {:>6}",
        "Operation", "Keys", "Key", "Value", "Logical", "Buffers", "Spare", "Peak"
    );
    row("New store", &store);

    let mut name = Vec::with_capacity(16);
    name.extend_from_slice(b"Ferrum");
    store.set(b"name".to_vec(), Value::String(name));
    row("Set name", &store);
    store.set(b"count".to_vec(), Value::String(b"9".to_vec()));
    row("Set count", &store);
    store.set(b"blob".to_vec(), Value::String(vec![0, 255, 13, 10]));
    row("Set blob", &store);
    store.set(b"blob".to_vec(), Value::String(vec![0]));
    row("Replace blob", &store);
    store.append(b"name".to_vec(), b"DB".to_vec())?;
    row("Append to name", &store);
    assert!(!store.set_if_absent(b"name".to_vec(), Value::String(vec![])));
    row("NX rejected", &store);
    store.incr(b"count".to_vec())?;
    row("Increment count", &store);
    store.delete(b"blob");
    row("Delete blob", &store);
    store.clear();
    row("Clear", &store);

    let s = store.stats();
    println!(
        "Writes {} | Deletions {} | Conditional rejections {} | Failures {}",
        s.successful_writes,
        s.successful_deletions,
        s.rejected_conditional_writes,
        s.failed_mutations
    );
    Ok(())
}
