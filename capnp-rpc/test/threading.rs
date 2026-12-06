//! Multi-threaded use of the RPC system.
//!
//! Upstream's tests drive both vats on one `LocalPool`, so they would pass even if a
//! handle were not thread safe. These tests put the server on its own thread and use
//! the capability handle from several threads at once; every test has a deadline so
//! that a deadlock fails instead of hanging.
//!
//! The client's `RpcSystem` has to be polled for the connection to make progress, so it
//! lives in a `LocalPool` on the thread that runs the calls. The point of the tests is
//! that the *capability handles* cross threads: the connection itself stays on the
//! thread that owns it, which is what the design intends.

use std::thread;
use std::time::Duration;

use capnp_rpc::{RpcSystem, new_client, rpc_twoparty_capnp, twoparty};
use futures::{Future, FutureExt};

use crate::impls;
use crate::test_capnp;

fn spawn(
    pool: &mut futures::executor::LocalPool,
    task: impl Future<Output = Result<(), capnp::Error>> + 'static,
) {
    use futures::task::LocalSpawnExt;
    pool.spawner()
        .spawn_local(task.map(|r| {
            if let Err(e) = r {
                panic!("Error on spawned task: {e:?}");
            }
        }))
        .unwrap();
}

/// Runs `run` on a fresh thread and fails if it does not finish within `timeout`.
fn with_deadline<T, F>(timeout: Duration, run: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (send, recv) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let _ = send.send(run());
    });
    match recv.recv_timeout(timeout) {
        Ok(value) => {
            handle.join().unwrap();
            value
        }
        Err(_) => panic!("timed out after {timeout:?}"),
    }
}

/// Runs the server side of a two-party connection on its own thread, and returns the
/// client side together with the pool that must keep driving it.
fn client_and_server(
    server: impl FnOnce(Box<dyn capnp_rpc::VatNetwork<rpc_twoparty_capnp::Side>>) + Send + 'static,
) -> (
    test_capnp::bootstrap::Client,
    futures::executor::LocalPool,
    thread::JoinHandle<()>,
) {
    let (client_writer, server_reader) = async_byte_channel::channel();
    let (server_writer, client_reader) = async_byte_channel::channel();

    let server = thread::spawn(move || {
        let network: Box<dyn capnp_rpc::VatNetwork<rpc_twoparty_capnp::Side>> =
            Box::new(twoparty::VatNetwork::new(
                server_reader,
                server_writer,
                rpc_twoparty_capnp::Side::Server,
                Default::default(),
            ));
        server(network);
    });

    let network = Box::new(twoparty::VatNetwork::new(
        client_reader,
        client_writer,
        rpc_twoparty_capnp::Side::Client,
        Default::default(),
    ));
    let mut pool = futures::executor::LocalPool::new();
    let mut rpc_system = RpcSystem::new(network, None);
    let client: test_capnp::bootstrap::Client =
        rpc_system.bootstrap(rpc_twoparty_capnp::Side::Server);
    spawn(&mut pool, rpc_system);
    (client, pool, server)
}

/// Gets the `test_interface` capability out of the bootstrap capability.
fn test_interface(
    pool: &mut futures::executor::LocalPool,
    client: &test_capnp::bootstrap::Client,
) -> test_capnp::test_interface::Client {
    let client = client.clone();
    pool.run_until(async move {
        let response = client.test_interface_request().send().promise.await?;
        let interface: test_capnp::test_interface::Client = response
            .get(&mut ::capnp::message::Budget::unbounded())?
            .get_cap()?;
        capnp::Result::Ok(interface)
    })
    .unwrap()
}

/// Stops driving the client connection and waits for the server side to exit.
fn shutdown(pool: futures::executor::LocalPool, server: thread::JoinHandle<()>) {
    drop(pool);
    server.join().unwrap();
}

#[test]
fn two_vats_on_separate_threads() {
    with_deadline(Duration::from_secs(30), || {
        let (client, mut pool, server) = client_and_server(|network| {
            let bootstrap: test_capnp::bootstrap::Client = new_client(impls::Bootstrap);
            let rpc_system = RpcSystem::new(network, Some(bootstrap.client));
            futures::executor::block_on(rpc_system).unwrap();
        });

        let interface = test_interface(&mut pool, &client);

        let value = pool
            .run_until(async move {
                let mut request = interface.foo_request();
                request
                    .get(&mut ::capnp::message::Budget::unbounded())
                    .set_i(123);
                request
                    .get(&mut ::capnp::message::Budget::unbounded())
                    .set_j(true);
                let response = request.send().promise.await?;
                Ok::<_, capnp::Error>(
                    response
                        .get(&mut ::capnp::message::Budget::unbounded())?
                        .get_x(&mut ::capnp::message::Budget::unbounded())?
                        .to_string()?,
                )
            })
            .unwrap();
        assert_eq!(value, "foo");

        shutdown(pool, server);
    });
}

#[test]
fn capability_handle_crosses_threads() {
    // A capability handle is cloned onto other threads and used there. Those threads
    // send the calls; this thread's pool drives the connection that answers them.
    with_deadline(Duration::from_secs(30), || {
        let (client, mut pool, server) = client_and_server(|network| {
            let bootstrap: test_capnp::bootstrap::Client = new_client(impls::Bootstrap);
            let rpc_system = RpcSystem::new(network, Some(bootstrap.client));
            futures::executor::block_on(rpc_system).unwrap();
        });

        let interface = test_interface(&mut pool, &client);

        // `Send + Sync` for the handle is what lets it be used from other threads.
        fn assert_send<T: Send + Sync>(_: &T) {}
        assert_send(&interface);

        let mut handles = Vec::new();
        for _thread_id in 0..4u32 {
            let interface = interface.clone();
            handles.push(thread::spawn(move || {
                futures::executor::block_on(async move {
                    for _ in 0..8u32 {
                        let mut request = interface.foo_request();
                        request
                            .get(&mut ::capnp::message::Budget::unbounded())
                            .set_i(123);
                        request
                            .get(&mut ::capnp::message::Budget::unbounded())
                            .set_j(true);
                        let response = request.send().promise.await.unwrap();
                        assert_eq!(
                            response
                                .get(&mut ::capnp::message::Budget::unbounded())
                                .unwrap()
                                .get_x(&mut ::capnp::message::Budget::unbounded())
                                .unwrap()
                                .to_string()
                                .unwrap(),
                            "foo"
                        );
                    }
                })
            }));
        }

        // The answers cannot arrive until this pool polls the connection, so keep
        // pumping it while the other threads send.
        while !handles.iter().all(|handle| handle.is_finished()) {
            pool.run_until_stalled();
            thread::sleep(Duration::from_millis(1));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        shutdown(pool, server);
    });
}

#[test]
fn dropping_a_promise_while_it_is_in_flight() {
    with_deadline(Duration::from_secs(30), || {
        let (client, mut pool, server) = client_and_server(|network| {
            let bootstrap: test_capnp::bootstrap::Client = new_client(impls::Bootstrap);
            let rpc_system = RpcSystem::new(network, Some(bootstrap.client));
            futures::executor::block_on(rpc_system).unwrap();
        });

        let interface = test_interface(&mut pool, &client);

        // Send a batch of calls and drop the promises without awaiting them.
        for _ in 0..32 {
            let mut request = interface.foo_request();
            request
                .get(&mut ::capnp::message::Budget::unbounded())
                .set_i(1);
            drop(request.send().promise);
        }
        // Let the connection process the cancellations.
        pool.run_until_stalled();

        shutdown(pool, server);
    });
}

#[test]
fn server_method_error_is_reported() {
    with_deadline(Duration::from_secs(30), || {
        let (client, mut pool, server) = client_and_server(|network| {
            let bootstrap: test_capnp::bootstrap::Client = new_client(impls::Bootstrap);
            let rpc_system = RpcSystem::new(network, Some(bootstrap.client));
            futures::executor::block_on(rpc_system).unwrap();
        });

        let interface = test_interface(&mut pool, &client);

        // `bar` is not implemented on the test interface, so the call fails.
        let result = pool.run_until(async move { interface.bar_request().send().promise.await });
        assert!(result.is_err());

        shutdown(pool, server);
    });
}
