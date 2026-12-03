@0xa1b2c3d4e5f60718;

struct Message {
  sender @0 :Text;
  kind @1 :Kind;
  body :union {
    text @2 :Text;
    attachment @3 :Attachment;
    reaction @4 :Text;
    none @5 :Void;
  }

  enum Kind {
    chat @0;
    file @1;
    emoji @2;
    system @3;
  }

  struct Attachment {
    name @0 :Text;
    size @1 :UInt64;
    tags @2 :List(Text);
    preview @3 :Preview;
  }

  struct Preview {
    width @0 :UInt32;
    height @1 :UInt32;
    format @2 :Format;
    enum Format {
      png @0;
      jpeg @1;
      unknown @2;
    }
  }
}

interface Chat {
  # Posts a message; the server assigns a sequence number.
  post @0 (message :Message) -> (seq :UInt64);

  # Returns the messages posted so far, in order.
  history @1 () -> (messages :List(Message));

  # Subscribes to new messages. The server calls back into the client for each one,
  # so a callback capability travels with the request.
  subscribe @2 (callback :Subscriber) -> (subscription :UInt64);

  # Cancels a subscription by the id `subscribe` returned.
  unsubscribe @3 (subscription :UInt64) -> (cancelled :Bool);
}

interface Subscriber {
  onMessage @0 (seq :UInt64, message :Message) -> ();
}
