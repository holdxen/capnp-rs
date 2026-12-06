@0xd1ff3d01e3c3b9a7;

enum Kind {
  a @0;
  b @1;
  c @2;
}

struct Everything {
  voidField @0 :Void;
  boolField @1 :Bool;
  int8Field @2 :Int8;
  int16Field @3 :Int16;
  int32Field @4 :Int32;
  int64Field @5 :Int64;
  uint8Field @6 :UInt8;
  uint16Field @7 :UInt16;
  uint32Field @8 :UInt32;
  uint64Field @9 :UInt64;
  float32Field @10 :Float32;
  float64Field @11 :Float64;
  textField @12 :Text;
  dataField @13 :Data;
  structField @14 :Everything;
  enumField @15 :Kind;

  voidList @16 :List(Void);
  boolList @17 :List(Bool);
  int8List @18 :List(Int8);
  int16List @19 :List(Int16);
  int32List @20 :List(Int32);
  int64List @21 :List(Int64);
  uint8List @22 :List(UInt8);
  float64List @23 :List(Float64);
  textList @24 :List(Text);
  dataList @25 :List(Data);
  structList @26 :List(Everything);
  enumList @27 :List(Kind);
  int32ListList @28 :List(List(Int32));

  union {
    unionUInt32 @29 :UInt32;
    unionText @30 :Text;
    unionStruct @31 :Everything;
  }

  group :group {
    groupInt32 @32 :Int32;
    groupText @33 :Text;
  }
}

struct Defaults {
  text @0 :Text = "hi";
  data @1 :Data = 0x"0102";
  struct @2 :Everything = (int32Field = 42, textField = "default");
  int32List @3 :List(Int32) = [1, 2, 3];
  enum @4 :Kind = c;
  uint64 @5 :UInt64 = 12345678901234567890;
  textList @6 :List(Text) = ["p", "q"];
}
