use std::env;

use revolt_database::AMQP;
use revolt_presence::clear_region;
use tokio::net::TcpListener;

#[macro_use]
extern crate log;

pub mod config;
pub mod events;

mod database;
mod hub;
mod limits;
mod resume;
mod typing;
mod websocket;

/// Stack for each worker thread. Handling some events (a channel created in a
/// server the socket is subscribed to) goes deep enough to overflow tokio's
/// default 2 MiB in a debug build, which aborts the whole gateway for every
/// user. 8 MiB leaves room in debug and a wide margin in release.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK_BYTES)
        .build()
        .expect("Failed to build the Tokio runtime")
        .block_on(run());
}

async fn run() {
    // Configure requirements for Bonfire.
    revolt_config::configure!(events);
    database::connect().await;

    // Clean up the current region information.
    let no_clear_region = env::var("NO_CLEAR_PRESENCE").unwrap_or_else(|_| "0".into()) == "1";
    if !no_clear_region {
        clear_region(None).await;
    }

    AMQP::new_auto().await;

    // Setup a TCP listener to accept WebSocket connections on.
    // By default, we bind to port 14703 on all interfaces.
    let bind = env::var("HOST").unwrap_or_else(|_| "0.0.0.0:14703".into());
    info!("Listening on host {bind}");
    let try_socket = TcpListener::bind(bind).await;
    let listener = try_socket.expect("Failed to bind");

    // Sockets that have not yet sent a session token are capped for the
    // process and for each address (see `limits`)
    let advanced = revolt_config::config().await.features.advanced;
    let max_unauthenticated = advanced.gateway_max_unauthenticated as usize;
    let max_per_address = advanced.gateway_max_unauthenticated_per_address as usize;

    // Start accepting new connections and spawn a client for each connection.
    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                // running out of descriptors is not the end of the gateway:
                // wait for some to come back
                warn!("Could not accept a connection: {error:?}");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(permit) =
            limits::pre_auth_gate().admit(addr.ip(), max_unauthenticated, max_per_address)
        else {
            info!("Too many unauthenticated sockets, refused {addr:?}");
            drop(stream);
            continue;
        };
        tokio::task::spawn(async move {
            info!("User connected from {addr:?}");
            websocket::client(database::get_db(), stream, addr, Some(permit)).await;
            info!("User disconnected from {addr:?}");
        });
    }
}
