@0xb2c3d4e5f6071829;

# A small schema whose only job is to give the serialization example something real to
# encode: one struct with a scalar, a text field, and a list.
struct Record {
  id @0 :UInt32;
  name @1 :Text;
  scores @2 :List(UInt16);
}
