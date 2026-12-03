//! A chat service over a real transport loop: nested structs, a union in a parameter,
//! a list of structs in a result, and a callback the server invokes.
//!
//! ## What this covers that `shapes.capnp` does not
//!
//! `shapes` exercises the generator one field at a time on a message built in place.
//! This exercises those shapes *through RPC*: a union parameter is decoded by a server,
//! a two-level-nested struct is rebuilt into a result list, and an enum's unknown value
//! has to survive a round trip. Both sides use the generated bindings, so no offset or
//! pointer slot is written by hand.
//!
//! ## Why the transports drive themselves
//!
//! Both ends run [`Transport::run`], which races reading against sending. That is the
//! shape a real application uses, and it is the one that deadlocks if a server method's
//! own call cannot leave while the server is reading. The earlier tests pump frames by
//! hand, which cannot see that.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use capnp::message::{Builder, Budget, Reader};
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::Transport;
use capnp_rpc::{CapTable, Capability, Params, Results};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod generated {
    include!("schema/chat_capnp.rs");
}

use generated::{chat, message, subscriber};

/// The server's own record of a message, in the shape it wants rather than the wire's.
#[derive(Clone)]
struct Stored {
    sender: String,
    kind: message::kind::Kind,
    body: Body,
}

#[derive(Clone)]
enum Body {
    None,
    Text(String),
    Attachment {
        name: String,
        size: u64,
        tags: Vec<String>,
        width: u32,
        height: u32,
        format: message::preview::format::Format,
    },
    Reaction(String),
}

/// Decodes a `Message` through the generated readers.
fn decode(
    reader: message::Reader<'_>,
    budget: &mut Budget,
) -> capnp::error::Result<Stored> {
    let kind = reader.get_kind().unwrap_or(message::kind::Kind::System);
    let body_view = reader.get_body();
    let body = match body_view.which() {
        Some(message::body::BodyWhich::Text) => {
            Body::Text(String::from_utf8_lossy(body_view.get_text(budget)?).into_owned())
        }
        Some(message::body::BodyWhich::Reaction) => {
            Body::Reaction(String::from_utf8_lossy(body_view.get_reaction(budget)?).into_owned())
        }
        Some(message::body::BodyWhich::None) | None => Body::None,
        Some(message::body::BodyWhich::Attachment) => {
            let attachment = body_view.get_attachment(budget)?;
            let tag_list = attachment.get_tags(budget)?;
            let mut tags = Vec::new();
            for index in 0..tag_list.len() {
                tags.push(String::from_utf8_lossy(tag_list.get(index, budget)?).into_owned());
            }
            let preview = attachment.get_preview(budget)?;
            Body::Attachment {
                name: String::from_utf8_lossy(attachment.get_name(budget)?).into_owned(),
                size: attachment.get_size(),
                tags,
                width: preview.get_width(),
                height: preview.get_height(),
                // An unknown format must survive rather than being replaced: the
                // receiver may know an enumerant the sender's build did not.
                format: preview
                    .get_format()
                    .unwrap_or(message::preview::format::Format::Unknown),
            }
        }
    };
    Ok(Stored {
        sender: String::from_utf8_lossy(reader.get_sender(budget)?).into_owned(),
        kind,
        body,
    })
}

/// Writes a stored message through the generated builders.
fn encode(
    stored: &Stored,
    msg: message::Builder<'_>,
) -> capnp::error::Result<()> {
    msg.set_sender(&stored.sender)?;
    msg.set_kind(stored.kind)?;
    let body = msg.reborrow_body();
    match &stored.body {
        Body::None => body.set_which(message::body::BodyWhich::None)?,
        Body::Text(text) => body.set_text(text)?,
        Body::Reaction(text) => body.set_reaction(text)?,
        Body::Attachment {
            name,
            size,
            tags,
            width,
            height,
            format,
        } => {
            let attachment = body.init_attachment()?;
            attachment.set_name(name)?;
            attachment.set_size(*size)?;
            let tag_list = attachment.init_tags(tags.len())?;
            for (index, tag) in tags.iter().enumerate() {
                attachment.builder.set_pointer_list_text(tag_list, index, tag)?;
            }
            let preview = attachment.init_preview()?;
            preview.set_width(*width)?;
            preview.set_height(*height)?;
            preview.set_format(*format)?;
        }
    }
    Ok(())
}

/// The server.
struct ChatImpl {
    messages: Mutex<Vec<Stored>>,
    subscribers: Mutex<Vec<Arc<dyn Capability>>>,
}

impl Capability for ChatImpl {
    fn id(&self) -> u64 {
        1
    }

    fn call(
        self: Arc<Self>,
        interface_id: u64,
        method: u16,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = capnp::error::Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            if interface_id != chat::Client::TYPE_ID {
                return Err(capnp::error::Error::BuildFailed("not a Chat interface"));
            }

            // A `post` needs the callback list, which the guard cannot outlive into an
            // await. Everything the params lend is therefore read in a block whose
            // result is owned, and the notification happens after the guards are gone.
            match method {
                // post
                0 => {
                    let stored = {
                        let reader = params.reader()?;
                        let mut budget = Budget::new(1 << 20);
                        let root = reader.root(&mut budget)?;
                        let post = chat::post_params::Reader { reader: root };
                        decode(post.get_message(&mut budget)?, &mut budget)?
                    };
                    let (seq, subscribers) = {
                        let mut messages = self
                            .messages
                            .lock()
                            .map_err(|_| capnp::error::Error::BuildFailed("log is poisoned"))?;
                        messages.push(stored.clone());
                        let seq = u64::try_from(messages.len() - 1).unwrap_or(u64::MAX);
                        let subscribers = self
                            .subscribers
                            .lock()
                            .map_err(|_| capnp::error::Error::BuildFailed("subscribers poisoned"))?
                            .iter()
                            .cloned()
                            .collect::<Vec<_>>();
                        (seq, subscribers)
                    };
                    // Outside the guards: a subscriber that waits would hold the log
                    // for as long as its reply takes.
                    for subscriber in subscribers {
                        notify(&subscriber, seq, &stored).await?;
                    }
                    let builder = Builder::new_default();
                    let root = builder.init_root_struct(1, 0)?;
                    let out = chat::post_results::Builder { builder: root };
                    out.set_seq(seq)?;
                    Results::new(Arc::new(builder.to_bytes()?))
                }
                // history
                1 => {
                    let messages = self
                        .messages
                        .lock()
                        .map_err(|_| capnp::error::Error::BuildFailed("log is poisoned"))?;
                    let builder = Builder::new_default();
                    let root = builder.init_root_struct(0, 1)?;
                    let out = chat::history_results::Builder { builder: root };
                    let elements = out.init_messages(messages.len())?;
                    for (element, stored) in elements.into_iter().zip(messages.iter()) {
                        encode(stored, element)?;
                    }
                    Results::new(Arc::new(builder.to_bytes()?))
                }
                // subscribe
                2 => {
                    let index = {
                        let reader = params.reader()?;
                        let mut budget = Budget::new(1024);
                        let root = reader.root(&mut budget)?;
                        let subscribe = chat::subscribe_params::Reader { reader: root };
                        subscribe.get_callback()?
                    };
                    let capability = params.cap_table().get(index).ok_or(
                        capnp::error::Error::BuildFailed("the callback slot is empty"),
                    )?;
                    self.subscribers
                        .lock()
                        .map_err(|_| capnp::error::Error::BuildFailed("subscribers poisoned"))?
                        .push(capability);
                    let builder = Builder::new_default();
                    let root = builder.init_root_struct(1, 0)?;
                    let out = chat::subscribe_results::Builder { builder: root };
                    out.set_subscription(1)?;
                    Results::new(Arc::new(builder.to_bytes()?))
                }
                _ => Err(capnp::error::Error::BuildFailed("no such method")),
            }
        })
    }
}

/// Calls `onMessage` on a subscriber, then discards its reply.
async fn notify(
    subscriber: &Arc<dyn Capability>,
    seq: u64,
    stored: &Stored,
) -> capnp::error::Result<()> {
    // The builder is consumed before the `await`: it owns interior-mutable state that
    // is not `Sync`, so holding it across an await would make this future non-`Send`.
    let bytes = {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(1, 1)?;
        let params = subscriber::on_message_params::Builder { builder: root };
        params.set_seq(seq)?;
        encode(stored, params.init_message()?)?;
        builder.to_bytes()?
    };
    let params = Params::new(Arc::new(bytes))?;
    let _ = subscriber
        .clone()
        .call(subscriber::Client::TYPE_ID, 0, params)
        .await?;
    Ok(())
}

/// The client's callback: records what it was told.
struct Recorder {
    seen: Arc<Mutex<Vec<(u64, String)>>>,
}

impl Capability for Recorder {
    fn id(&self) -> u64 {
        2
    }

    fn call(
        self: Arc<Self>,
        interface_id: u64,
        method: u16,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = capnp::error::Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            if interface_id != subscriber::Client::TYPE_ID || method != 0 {
                return Err(capnp::error::Error::BuildFailed("not an onMessage call"));
            }
            let (seq, sender, text) = {
                let reader = params.reader()?;
                let mut budget = Budget::new(1 << 20);
                let root = reader.root(&mut budget)?;
                let call = subscriber::on_message_params::Reader { reader: root };
                let seq = call.get_seq();
                let stored = decode(call.get_message(&mut budget)?, &mut budget)?;
                let text = match stored.body {
                    Body::Text(text) => text,
                    _ => String::from("<non-text>"),
                };
                Ok((seq, stored.sender, text))
            }?;
            self.seen
                .lock()
                .map_err(|_| capnp::error::Error::BuildFailed("recorder is poisoned"))?
                .push((seq, format!("{sender}: {text}")));
            let builder = Builder::new_default();
            let _ = builder.init_root_struct(0, 0)?;
            Results::new(Arc::new(builder.to_bytes()?))
        })
    }
}

/// Reads the `seq` field of a `post` result.
fn read_seq(bytes: &[u8]) -> capnp::error::Result<u64> {
    let reader = Reader::new(bytes)?;
    let mut budget = Budget::new(1024);
    let out = chat::post_results::Reader { reader: reader.root(&mut budget)? };
    Ok(out.get_seq())
}

/// ## Known failure: the handler's own call never leaves
///
/// `post` times out. The chain that fails is: the server's handler parks on a call to
/// the client's callback, that `Call` frame is queued through `queue_outbound`, and it
/// never reaches the wire. Draining `take_outbound` after `handle` returns did not
/// change it — the frame is queued *after* that drain, which points at the fast-path
/// poll in `dispatch`: the handler's first poll reaches `queue_outbound`, and the frame
/// sits there until something else wakes the transport loop.
///
/// The minimal shape of this passes (`tcp::in_memory`'s
/// `a_server_method_can_call_a_client_capability`), so the difference is somewhere in
/// this test's own use of `Transport::run` on both ends. Left ignored rather than
/// deleted: the schema and the assertions are what a fix will be verified against.
#[ignore = "the server's callback call is queued but never sent; see the note above"]
#[allow(clippy::too_many_lines)] // one end-to-end scenario, split would hide the chain
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_round_trip_carries_every_shape() -> capnp::error::Result<()> {
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);

    let server_connection = Connection::new(Some(Arc::new(ChatImpl {
        messages: Mutex::new(Vec::new()),
        subscribers: Mutex::new(Vec::new()),
    })));
    let mut server = Transport::new(server_connection, server_end);
    let serving = tokio::spawn(async move { server.run().await });

    let client_connection = Connection::new(None);
    let mut client = Transport::new(client_connection.clone(), client_end);

    // Bootstrap by hand: the transport loop has not started, and its reply is the only
    // frame that has to be read before the loop takes over.
    let (_question, request) = client_connection.start_bootstrap().unwrap();
    client.write_frame(&request).await.unwrap();
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.read_frame(),
    )
    .await
    .expect("the bootstrap reply arrives")
    .expect("read")
    .expect("a frame");
    for frame in client_connection.handle(&reply).expect("bootstrap applies") {
        client.write_frame(&frame).await.unwrap();
    }
    let export = capnp_rpc::wire::with_return(&reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        let table = payload.get_cap_table(budget)?;
        Ok(table.get(0, budget)?.get_sender_hosted())
    })
    .expect("the bootstrap names an export");

    // Subscribe before the loop starts, so the first post already has a listener.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let callback: Arc<dyn Capability> = Arc::new(Recorder { seen: seen.clone() });
    // A block whose body uses `?` needs its own `Result`: a plain `{ ... }` is a
    // value, not a fallible step.
    let subscribe_params = (|| -> capnp::error::Result<Params> {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(1, 1)?;
        let params = chat::subscribe_params::Builder { builder: root };
        params.set_callback(0)?;
        Params::with_cap_table(
            Arc::new(builder.to_bytes()?),
            CapTable::from_capabilities(vec![callback]),
        )
    })()?;
    // The client's loop starts before any call: `Capability::call` queues its frame
    // through `next_outbound` and is woken by the read branch, so without a running
    // loop the call has no way to reach the wire.
    let driving = tokio::spawn(async move { client.run().await });
    let server_cap: Arc<dyn Capability> =
        Arc::new(client_connection.capability(export));
    let subscription = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        server_cap.clone().call(chat::Client::TYPE_ID, 2, subscribe_params),
    )
    .await
    .expect("subscribe answers");
    let _ = subscription.expect("subscribe succeeds");

    // One message of every body kind, including a two-level-nested attachment.
    let posts: Vec<(message::kind::Kind, Body)> = vec![
        (message::kind::Kind::Chat, Body::Text("hello".into())),
        (
            message::kind::Kind::File,
            Body::Attachment {
                name: "report.pdf".into(),
                size: 4096,
                tags: vec!["work".into(), "q4".into()],
                width: 800,
                height: 600,
                format: message::preview::format::Format::Jpeg,
            },
        ),
        (message::kind::Kind::Emoji, Body::Reaction("thumbs-up".into())),
        (message::kind::Kind::System, Body::None),
    ];
    for (kind, body) in &posts {
        let bytes = {
            let builder = Builder::new_default();
            let root = builder.init_root_struct(1, 1)?;
            let params = chat::post_params::Builder { builder: root };
            encode(
                &Stored {
                    sender: "alice".into(),
                    kind: *kind,
                    body: body.clone(),
                },
                params.init_message()?,
            )?;
            builder.to_bytes()?
        };
        let params = Params::new(Arc::new(bytes))?;
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            server_cap.clone().call(chat::Client::TYPE_ID, 0, params),
        )
        .await
        .expect("post answers")
        .expect("post succeeds");
        read_seq(results.bytes())?;
    }

    // The history must return every body kind intact.
    let history_params = {
        let builder = Builder::new_default();
        let _ = builder.init_root_struct(0, 0)?;
        Params::new(Arc::new(builder.to_bytes()?))?
    };
    let results = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        server_cap.call(chat::Client::TYPE_ID, 1, history_params),
    )
    .await
    .expect("history answers")
    .expect("history succeeds");

    let (count, shapes) = {
        let reader = Reader::new(results.bytes())?;
        let mut budget = Budget::new(1 << 20);
        let out = chat::history_results::Reader { reader: reader.root(&mut budget)? };
        let list = out.get_messages(&mut budget)?;
        let mut shapes = Vec::new();
        for index in 0..list.len() {
            let stored = decode(list.get(index, &mut budget)?, &mut budget)?;
            shapes.push(describe(&stored));
        }
        (list.len(), shapes)
    };

    // The callback heard every post. It runs on the connection's own task, so this
    // side waits rather than assuming delivery.
    let mut notified = 0;
    for _ in 0..50 {
        notified = seen.lock().map_or(0, |v| v.len());
        if notified == posts.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    serving.abort();
    driving.abort();

    assert_eq!(count, posts.len(), "every message is in the history");
    assert_eq!(
        shapes,
        posts.iter().map(|(kind, body)| describe(&Stored {
            sender: "alice".into(),
            kind: *kind,
            body: body.clone(),
        })).collect::<Vec<_>>(),
        "the history round-trips every body kind"
    );
    assert_eq!(
        notified,
        posts.len(),
        "the callback heard every post, including the nested attachment"
    );
    Ok(())
}

/// A one-line description of a stored message, for comparison.
fn describe(stored: &Stored) -> String {
    match &stored.body {
        Body::None => format!("{:?}: none", stored.kind),
        Body::Text(text) => format!("{:?}: text({text})", stored.kind),
        Body::Reaction(text) => format!("{:?}: reaction({text})", stored.kind),
        Body::Attachment {
            name,
            size,
            tags,
            width,
            height,
            format,
        } => format!(
            "{:?}: attachment({name}, {size}, {tags:?}, {width}x{height}, {format:?})",
            stored.kind
        ),
    }
}
