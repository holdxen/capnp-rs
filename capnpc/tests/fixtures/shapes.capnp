@0xf1a2b3c4d5e60718;

# Every field shape a generator has to handle, in one schema. A shape only exercises the
# generator when a value is *written and read back*, so this schema exists to be run, not
# only to be compiled.

struct Shapes {
  # Plain scalars.
  u8Field @0 :UInt8;
  i32Field @1 :Int32;
  f64Field @2 :Float64;
  boolField @3 :Bool;

  # Non-zero defaults. Cap'n Proto stores `value XOR default`, so a defaulted field is
  # where an unmasked write silently inverts the value.
  u16Default @4 :UInt16 = 1000;
  i64Default @5 :Int64 = -2;
  f32Default @6 :Float32 = 1.5;
  boolDefaultTrue @7 :Bool = true;
  textDefault @8 :Text = "unset";
  dataDefault @9 :Data = "\x01\x02";

  # A group: shares the parent's storage, so a reader that follows it as a struct lands
  # on the wrong word.
  details :group {
    count @10 :UInt32;
    label @11 :Text;
  }

  # A list of structs, and a list of lists.
  children @12 :List(Child);
  matrix @13 :List(List(UInt32));

  # An interface field: the wire carries a capability table index.
  target @14 :Target;

  struct Child {
    id @0 :UInt32;
    name @1 :Text;
  }

  interface Target {
    ping @0 ();
  }
}
