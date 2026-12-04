@0xf1e2a3b4c5d60718;

struct Item { name @0 :Text; }

struct Holder {
  structField @0 :Item;
  textField @1 :Text;
  listField @2 :List(Int32);
}

struct Root {
  a @0 :Holder;
  b @1 :Holder;
}
