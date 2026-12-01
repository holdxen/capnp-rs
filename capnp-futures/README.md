# capnp-futures

Asynchronous reading and writing of Cap'n Proto messages.

Skeleton: `read_message` returns an `impl Future + Send`, and a test pins that
property down. Streaming readers/writers come later.

Because the runtime's message types are immutable and `Sync`, futures can hold
borrowed segments across `await` points without becoming `!Send`.
