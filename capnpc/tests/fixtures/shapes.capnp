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

  # The typed list views: each of these has its own reader type, and the getter that
  # refers to it had never been generated into a crate that depends only on `capnp`.
  names @15 :List(Text);
  blobs @16 :List(Data);
  kinds @17 :List(Kind);
  counts @18 :List(UInt32);

  # A union whose members have non-zero defaults. `value XOR default` and the union
  # discriminant meet here: both a masked write and a selection.
  choice :union {
    plain @19 :UInt16 = 500;
    flag @20 :Bool = true;
    note @21 :Text = "none";
    missing @22 :Void;
  }

  # An interface field: the wire carries a capability table index.
  target @14 :Target;

  # A list of interfaces. Elements are pointer words holding table indices, so this is
  # the one list shape whose element is neither a value to decode nor a location to
  # follow — a raw `ListBody` would leave the caller no way to read an index.
  targets @23 :List(Target);

  # A bit-packed list: eight elements share one byte, so the shared
  # `set_primitive_list_element` mask arithmetic would clobber the neighbours.
  flags @24 :List(Bool);

  # A union whose members include a list and a struct: selecting a member is part of
  # writing it, and an initializer that only allocates leaves the discriminant stale.
  listChoice :union {
    nothing @28 :Void;
    listNames @29 :List(Text);
    listCounts @30 :List(UInt32);
    listChild @31 :Child;
    # A *list of structs* member: the struct-element branch of the list initializer
    # emits its own selection, so it needs its own test.
    listChildren @32 :List(Child);
  }

  # A list of lists of structs. The inner list is inline-composite, which
  # `init_pointer_list_element` refuses by design; without a separate entry point the
  # outer list can be allocated and never filled.
  rows @27 :List(List(Child));

  # An enum field defaulting to a non-first enumerant. The wire stores
  # `value XOR default`, so writing the logical code `first` (0) has to store 1;
  # storing 0 makes the reader add the default back and report `second`.
  kindDefault @25 :Kind = second;
  kindPlain @26 :Kind;

  enum Kind {
    first @0;
    second @1;
    third @2;
  }

  struct Child {
    id @0 :UInt32;
    name @1 :Text;
  }

  interface Target {
    ping @0 ();
  }
}
