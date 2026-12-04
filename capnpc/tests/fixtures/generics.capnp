@0xb1c2d3e4f5a60718;

struct Item { name @0 :Text; }

struct Box(T) {
  value @0 :T;
  label @1 :Text;
}

struct UseBox {
  itemBox @0 :Box(Item);
  textBox @1 :Box(Text);
  anyBox @2 :Box(AnyPointer);
}
