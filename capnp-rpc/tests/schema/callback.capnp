@0xd2f3e4a5b6c7d8e9;

interface Callback {
  ping @0 ();
}

interface Greeter {
  greet @0 (name :Text, replyTo :Callback) -> (message :Text);
}
