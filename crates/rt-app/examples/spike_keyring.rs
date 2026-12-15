//! Spike D3 (M0-22), keychain: a secret written by one process is read by the next.
//! Run twice: `cargo run -p rt-app --example spike_keyring -- set`, then `-- get` (which deletes it).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use keyring_core::Entry;

const SERVICE: &str = "rust-table-spike";
const USER: &str = "spike@127.0.0.1:5432";

fn main() {
    keyring_core::set_default_store(apple_native_keyring_store::keychain::Store::new().unwrap());
    let entry = Entry::new(SERVICE, USER).unwrap();
    match std::env::args().nth(1).as_deref() {
        Some("set") => {
            entry.set_password("s3cret with spaces & ünïcode").unwrap();
            println!(
                "set: stored in the login keychain (pid {})",
                std::process::id()
            );
        }
        Some("get") => {
            let read = entry.get_password();
            println!(
                "get: pid {} read {:?}",
                std::process::id(),
                read.as_deref().map(|p| p == "s3cret with spaces & ünïcode")
            );
            entry.delete_credential().unwrap();
            println!(
                "get: deleted; read again = {:?}",
                entry.get_password().map(|_| ()).map_err(|e| e.to_string())
            );
        }
        _ => println!("usage: spike_keyring set|get"),
    }
}
