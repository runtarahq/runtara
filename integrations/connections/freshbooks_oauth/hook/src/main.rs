// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `freshbooks_oauth` connection type's hooks, as the command runtara places.

#[cfg(target_os = "wasi")]
fn main() -> std::process::ExitCode {
    runtara_connection_hook::main(runtara_connection_freshbooks_oauth::hook)
}

#[cfg(not(target_os = "wasi"))]
fn main() {
    eprintln!("a connection hook runs as a WASI command (wasm32-wasip2)");
    std::process::exit(2);
}
