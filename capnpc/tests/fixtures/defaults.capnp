@0xcafe1234dead00aa;

# Pointer defaults: a struct literal, a primitive list, a struct list, and text.
# The values are deliberately different from the element struct's own field default
# (`Inner.a = 7`), so a reader that skips the XOR rule reports a different number.

struct Inner {
  a @0 :UInt32 = 7;
  text @1 :Text;
}

struct Holder {
  s @0 :Inner = (a = 42, text = "hi");
  l @1 :List(UInt32) = [1, 2, 3];
  sl @2 :List(Inner) = [(a = 1, text = "a"), (a = 2)];
  t @3 :Text = "x";
  # An explicitly empty default is stored as a null pointer; it must not produce a
  # `static` object, and reading it must fall back to the element type's own defaults.
  e @4 :Inner = ();
  el @5 :List(UInt32) = [];
}