@0xc1d2e3f4a5b60718;

struct Item { name @0 :Text; }

struct Pair(A, B) {
  first @0 :A;
  second @1 :B;
}

struct UsePair {
  pairIT @0 :Pair(Item, Text);
  pairTI @1 :Pair(Text, Item);
}
