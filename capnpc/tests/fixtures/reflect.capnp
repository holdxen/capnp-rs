@0xc0ffee1234567890;

# The reflection layer's schema tables: an enum, an annotated field, and a recursive
# struct. Each thing here is something a dynamic caller can only see if the generator
# put it in the table, so the test that consumes this schema fails when a table loses it.

struct Range {
  min @0 :UInt32;
  max @1 :UInt32;
}

annotation lengthRange(field) :Range;
# Bounds a list's element count.

annotation marker(field) :Void;
# Carries no value: a use is identified by its id alone, which is the case a reader
# that only looks at annotation *values* would miss.

struct Item {
  id @0 :UInt32;
  name @1 :Text;
}

struct Container {
  items @0 :List(Item) $lengthRange((min = 1, max = 3));
  tags @1 :List(Text);
  label @2 :Text $marker;
  kind @3 :Kind;
  kindList @4 :List(Kind);
  child @5 :Container;

  enum Kind {
    alpha @0;
    beta @1;
    gamma @2;
  }
}
