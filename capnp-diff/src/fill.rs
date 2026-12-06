//! Writes the same logical message through both implementations and compares the
//! serialized bytes.

use crate::{fork, upstream};

/// Everything a message in this test can contain, independent of either runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub bool_field: bool,
    pub int8_field: i8,
    pub int16_field: i16,
    pub int32_field: i32,
    pub int64_field: i64,
    pub uint8_field: u8,
    pub uint16_field: u16,
    pub uint32_field: u32,
    pub uint64_field: u64,
    pub float32_field: f32,
    pub float64_field: f64,
    pub text_field: String,
    pub data_field: Vec<u8>,
    pub struct_field: Option<Box<Sample>>,
    pub enum_field: SampleKind,
    pub void_list_len: u32,
    pub bool_list: Vec<bool>,
    pub int8_list: Vec<i8>,
    pub int16_list: Vec<i16>,
    pub int32_list: Vec<i32>,
    pub int64_list: Vec<i64>,
    pub uint8_list: Vec<u8>,
    pub float64_list: Vec<f64>,
    pub text_list: Vec<String>,
    pub data_list: Vec<Vec<u8>>,
    pub struct_list: Vec<Sample>,
    pub enum_list: Vec<SampleKind>,
    pub int32_list_list: Vec<Vec<i32>>,
    pub union_field: UnionField,
    pub group_int32: i32,
    pub group_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SampleKind {
    A,
    B,
    C,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UnionField {
    Uint32(u32),
    Text(String),
    Struct(Box<Sample>),
}

impl Sample {
    fn new(depth: u32, seed: u64) -> Self {
        let mut random = Random::new(seed);
        let mut sample = leaf(&mut random);
        if depth > 0 {
            let outer = sample.clone();
            sample.struct_field = Some(Box::new(Sample::new(depth - 1, seed ^ 0x5555)));
            for _ in 0..random.count(3) {
                let mut element = leaf(&mut random);
                element.enum_field = random.kind();
                element.union_field = UnionField::Struct(Box::new(leaf(&mut random)));
                sample.struct_list.push(element);
            }
            if let UnionField::Struct(_) = outer.union_field {
                sample.union_field =
                    UnionField::Struct(Box::new(Sample::new(depth - 1, seed ^ 0xaaaa)));
            }
        }
        sample
    }
}

/// A struct with no nested structs of its own.
fn leaf_simple(random: &mut Random) -> Sample {
    let mut sample = leaf(random);
    sample.struct_field = None;
    sample.struct_list.clear();
    sample.union_field = UnionField::Uint32(0);
    sample
}

fn leaf(random: &mut Random) -> Sample {
    let bool_field = random.byte() & 1 == 0;
    let int8_field = random.byte() as i8;
    let int16_field = random.word() as i16;
    let int32_field = random.word() as i32;
    let int64_field = random.long() as i64;
    let uint8_field = random.byte();
    let uint16_field = random.word() as u16;
    let uint32_field = random.word();
    let uint64_field = random.long();
    let float32_field = random.word() as f32;
    let float64_field = random.long() as f64;
    let text_field = random.string(16);
    let data_field = random.data();
    let enum_field = random.kind();

    let mut bool_list = Vec::new();
    for _ in 0..random.count(6) {
        bool_list.push(random.byte() & 1 == 0);
    }
    let mut int8_list = Vec::new();
    for _ in 0..random.count(6) {
        int8_list.push(random.byte() as i8);
    }
    let mut int16_list = Vec::new();
    for _ in 0..random.count(6) {
        int16_list.push(random.word() as i16);
    }
    let mut int32_list = Vec::new();
    for _ in 0..random.count(6) {
        int32_list.push(random.word() as i32);
    }
    let mut int64_list = Vec::new();
    for _ in 0..random.count(6) {
        int64_list.push(random.long() as i64);
    }
    let mut uint8_list = Vec::new();
    for _ in 0..random.count(6) {
        uint8_list.push(random.byte());
    }
    let mut float64_list = Vec::new();
    for _ in 0..random.count(4) {
        float64_list.push(random.long() as f64);
    }
    let mut text_list = Vec::new();
    for _ in 0..random.count(3) {
        text_list.push(random.string(9));
    }
    let mut data_list = Vec::new();
    for _ in 0..random.count(3) {
        data_list.push(random.data());
    }
    let mut enum_list = Vec::new();
    for _ in 0..random.count(5) {
        enum_list.push(random.kind());
    }
    let mut int32_list_list = Vec::new();
    for _ in 0..random.count(3) {
        let mut inner = Vec::new();
        for _ in 0..random.count(4) {
            inner.push(random.word() as i32);
        }
        int32_list_list.push(inner);
    }

    let union_field = match random.byte() % 3 {
        0 => UnionField::Uint32(random.word()),
        1 => UnionField::Text(random.string(8)),
        _ => UnionField::Struct(Box::new(leaf_simple(random))),
    };
    let group_int32 = random.word() as i32;
    let group_text = random.string(12);

    Sample {
        bool_field,
        int8_field,
        int16_field,
        int32_field,
        int64_field,
        uint8_field,
        uint16_field,
        uint32_field,
        uint64_field,
        float32_field,
        float64_field,
        text_field,
        data_field,
        struct_field: None,
        enum_field,
        void_list_len: random.count(4),
        bool_list,
        int8_list,
        int16_list,
        int32_list,
        int64_list,
        uint8_list,
        float64_list,
        text_list,
        data_list,
        struct_list: Vec::new(),
        enum_list,
        int32_list_list,
        union_field,
        group_int32,
        group_text,
    }
}

struct Random {
    state: u64,
}

impl Random {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn long(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.state ^ (self.state >> 29)
    }

    fn word(&mut self) -> u32 {
        self.long() as u32
    }

    fn byte(&mut self) -> u8 {
        self.long() as u8
    }

    /// Printable bytes, so the same bytes are valid UTF-8 text in both runtimes.
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| b'a' + (self.byte() % 26)).collect()
    }

    /// A random count below `limit`.
    fn count(&mut self, limit: u8) -> u32 {
        u32::from(self.byte() % limit)
    }

    /// A random string of 1 to `max_len` printable bytes.
    fn string(&mut self, max_len: u8) -> String {
        let len = 1 + (self.byte() % max_len) as usize;
        String::from_utf8(self.bytes(len)).unwrap()
    }

    /// Random data of 0 to 7 bytes.
    fn data(&mut self) -> Vec<u8> {
        let len = (self.byte() % 8) as usize;
        self.bytes(len)
    }

    fn kind(&mut self) -> SampleKind {
        match self.byte() % 3 {
            0 => SampleKind::A,
            1 => SampleKind::B,
            _ => SampleKind::C,
        }
    }
}

pub fn kind_to_fork(kind: SampleKind) -> fork::diff_capnp::Kind {
    match kind {
        SampleKind::A => fork::diff_capnp::Kind::A,
        SampleKind::B => fork::diff_capnp::Kind::B,
        SampleKind::C => fork::diff_capnp::Kind::C,
    }
}

pub fn kind_to_upstream(kind: SampleKind) -> upstream::diff_capnp::Kind {
    match kind {
        SampleKind::A => upstream::diff_capnp::Kind::A,
        SampleKind::B => upstream::diff_capnp::Kind::B,
        SampleKind::C => upstream::diff_capnp::Kind::C,
    }
}

pub fn fill_fork(mut builder: fork::diff_capnp::everything::Builder<'_>, sample: &Sample) {
    builder.set_bool_field(sample.bool_field);
    builder.set_int8_field(sample.int8_field);
    builder.set_int16_field(sample.int16_field);
    builder.set_int32_field(sample.int32_field);
    builder.set_int64_field(sample.int64_field);
    builder.set_uint8_field(sample.uint8_field);
    builder.set_uint16_field(sample.uint16_field);
    builder.set_uint32_field(sample.uint32_field);
    builder.set_uint64_field(sample.uint64_field);
    builder.set_float32_field(sample.float32_field);
    builder.set_float64_field(sample.float64_field);
    builder.set_text_field(sample.text_field.clone());
    builder.set_data_field(&sample.data_field[..]);
    builder.set_enum_field(kind_to_fork(sample.enum_field));

    builder.reborrow().init_void_list(sample.void_list_len);
    let mut list = builder
        .reborrow()
        .init_bool_list(sample.bool_list.len() as u32);
    for (i, value) in sample.bool_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int8_list(sample.int8_list.len() as u32);
    for (i, value) in sample.int8_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int16_list(sample.int16_list.len() as u32);
    for (i, value) in sample.int16_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int32_list(sample.int32_list.len() as u32);
    for (i, value) in sample.int32_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int64_list(sample.int64_list.len() as u32);
    for (i, value) in sample.int64_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_uint8_list(sample.uint8_list.len() as u32);
    for (i, value) in sample.uint8_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_float64_list(sample.float64_list.len() as u32);
    for (i, value) in sample.float64_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_text_list(sample.text_list.len() as u32);
    for (i, value) in sample.text_list.iter().enumerate() {
        list.set(i as u32, &value[..]);
    }
    let mut list = builder
        .reborrow()
        .init_data_list(sample.data_list.len() as u32);
    for (i, value) in sample.data_list.iter().enumerate() {
        list.set(i as u32, &value[..]);
    }
    let mut list = builder
        .reborrow()
        .init_struct_list(sample.struct_list.len() as u32);
    for (i, value) in sample.struct_list.iter().enumerate() {
        fill_fork(list.reborrow().get(i as u32), value);
    }
    let mut list = builder
        .reborrow()
        .init_enum_list(sample.enum_list.len() as u32);
    for (i, value) in sample.enum_list.iter().enumerate() {
        list.set(i as u32, kind_to_fork(*value));
    }
    let mut list = builder
        .reborrow()
        .init_int32_list_list(sample.int32_list_list.len() as u32);
    for (i, value) in sample.int32_list_list.iter().enumerate() {
        let mut inner = list.reborrow().init(i as u32, value.len() as u32);
        for (j, element) in value.iter().enumerate() {
            inner.set(j as u32, *element);
        }
    }

    let mut group = builder.reborrow().init_group();
    group.set_group_int32(sample.group_int32);
    group.set_group_text(sample.group_text.clone());

    if let Some(inner) = &sample.struct_field {
        fill_fork(builder.reborrow().init_struct_field(), inner);
    }

    // Consumes `builder`: must come last.
    match sample.union_field.clone() {
        UnionField::Uint32(value) => builder.set_union_u_int32(value),
        UnionField::Text(value) => builder.set_union_text(value),
        UnionField::Struct(value) => fill_fork(builder.init_union_struct(), &value),
    }
}

pub fn fill_upstream(mut builder: upstream::diff_capnp::everything::Builder<'_>, sample: &Sample) {
    builder.set_bool_field(sample.bool_field);
    builder.set_int8_field(sample.int8_field);
    builder.set_int16_field(sample.int16_field);
    builder.set_int32_field(sample.int32_field);
    builder.set_int64_field(sample.int64_field);
    builder.set_uint8_field(sample.uint8_field);
    builder.set_uint16_field(sample.uint16_field);
    builder.set_uint32_field(sample.uint32_field);
    builder.set_uint64_field(sample.uint64_field);
    builder.set_float32_field(sample.float32_field);
    builder.set_float64_field(sample.float64_field);
    builder.set_text_field(sample.text_field.clone());
    builder.set_data_field(&sample.data_field[..]);
    builder.set_enum_field(kind_to_upstream(sample.enum_field));

    builder.reborrow().init_void_list(sample.void_list_len);
    let mut list = builder
        .reborrow()
        .init_bool_list(sample.bool_list.len() as u32);
    for (i, value) in sample.bool_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int8_list(sample.int8_list.len() as u32);
    for (i, value) in sample.int8_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int16_list(sample.int16_list.len() as u32);
    for (i, value) in sample.int16_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int32_list(sample.int32_list.len() as u32);
    for (i, value) in sample.int32_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_int64_list(sample.int64_list.len() as u32);
    for (i, value) in sample.int64_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_uint8_list(sample.uint8_list.len() as u32);
    for (i, value) in sample.uint8_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_float64_list(sample.float64_list.len() as u32);
    for (i, value) in sample.float64_list.iter().enumerate() {
        list.set(i as u32, *value);
    }
    let mut list = builder
        .reborrow()
        .init_text_list(sample.text_list.len() as u32);
    for (i, value) in sample.text_list.iter().enumerate() {
        list.set(i as u32, &value[..]);
    }
    let mut list = builder
        .reborrow()
        .init_data_list(sample.data_list.len() as u32);
    for (i, value) in sample.data_list.iter().enumerate() {
        list.set(i as u32, &value[..]);
    }
    let mut list = builder
        .reborrow()
        .init_struct_list(sample.struct_list.len() as u32);
    for (i, value) in sample.struct_list.iter().enumerate() {
        fill_upstream(list.reborrow().get(i as u32), value);
    }
    let mut list = builder
        .reborrow()
        .init_enum_list(sample.enum_list.len() as u32);
    for (i, value) in sample.enum_list.iter().enumerate() {
        list.set(i as u32, kind_to_upstream(*value));
    }
    let mut list = builder
        .reborrow()
        .init_int32_list_list(sample.int32_list_list.len() as u32);
    for (i, value) in sample.int32_list_list.iter().enumerate() {
        let mut inner = list.reborrow().init(i as u32, value.len() as u32);
        for (j, element) in value.iter().enumerate() {
            inner.set(j as u32, *element);
        }
    }

    let mut group = builder.reborrow().init_group();
    group.set_group_int32(sample.group_int32);
    group.set_group_text(sample.group_text.clone());

    if let Some(inner) = &sample.struct_field {
        fill_upstream(builder.reborrow().init_struct_field(), inner);
    }

    // Consumes `builder`: must come last.
    match sample.union_field.clone() {
        UnionField::Uint32(value) => builder.set_union_u_int32(value),
        UnionField::Text(value) => builder.set_union_text(value),
        UnionField::Struct(value) => fill_upstream(builder.init_union_struct(), &value),
    }
}

/// Reads a message written by `fill_fork` back into a `Sample`.
pub fn read_fork(reader: fork::diff_capnp::everything::Reader<'_>) -> Sample {
    let mut sample = Sample {
        bool_field: reader.get_bool_field(),
        int8_field: reader.get_int8_field(),
        int16_field: reader.get_int16_field(),
        int32_field: reader.get_int32_field(),
        int64_field: reader.get_int64_field(),
        uint8_field: reader.get_uint8_field(),
        uint16_field: reader.get_uint16_field(),
        uint32_field: reader.get_uint32_field(),
        uint64_field: reader.get_uint64_field(),
        float32_field: reader.get_float32_field(),
        float64_field: reader.get_float64_field(),
        text_field: reader
            .get_text_field(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .to_string()
            .unwrap(),
        data_field: reader
            .get_data_field(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .to_vec(),
        struct_field: None,
        enum_field: match reader.get_enum_field().unwrap() {
            fork::diff_capnp::Kind::A => SampleKind::A,
            fork::diff_capnp::Kind::B => SampleKind::B,
            fork::diff_capnp::Kind::C => SampleKind::C,
        },
        void_list_len: reader
            .get_void_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .len(),
        bool_list: reader
            .get_bool_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        int8_list: reader
            .get_int8_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        int16_list: reader
            .get_int16_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        int32_list: reader
            .get_int32_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        int64_list: reader
            .get_int64_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        uint8_list: reader
            .get_uint8_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        float64_list: reader
            .get_float64_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .collect(),
        text_list: reader
            .get_text_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .map(|text| String::from_utf8(text.unwrap().as_bytes().to_vec()).unwrap())
            .collect(),
        data_list: reader
            .get_data_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .map(|data| data.unwrap().to_vec())
            .collect(),
        struct_list: reader
            .get_struct_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .map(read_fork)
            .collect(),
        enum_list: reader
            .get_enum_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .map(|kind| match kind.unwrap() {
                fork::diff_capnp::Kind::A => SampleKind::A,
                fork::diff_capnp::Kind::B => SampleKind::B,
                fork::diff_capnp::Kind::C => SampleKind::C,
            })
            .collect(),
        int32_list_list: reader
            .get_int32_list_list(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .iter()
            .map(|list| list.unwrap().iter().collect())
            .collect(),
        union_field: match reader
            .which(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
        {
            fork::diff_capnp::everything::Which::UnionUInt32(value) => UnionField::Uint32(value),
            fork::diff_capnp::everything::Which::UnionText(text) => {
                UnionField::Text(String::from_utf8(text.unwrap().as_bytes().to_vec()).unwrap())
            }
            fork::diff_capnp::everything::Which::UnionStruct(inner) => {
                UnionField::Struct(Box::new(read_fork(inner.unwrap())))
            }
        },
        group_int32: 0,
        group_text: String::new(),
    };
    let group = reader.get_group();
    sample.group_int32 = group.get_group_int32();
    sample.group_text = String::from_utf8(
        group
            .get_group_text(&mut capnp_rs::message::Budget::unbounded())
            .unwrap()
            .as_bytes()
            .to_vec(),
    )
    .unwrap();
    if reader.has_struct_field() {
        sample.struct_field = Some(Box::new(read_fork(
            reader
                .get_struct_field(&mut capnp_rs::message::Budget::unbounded())
                .unwrap(),
        )));
    }
    sample
}

/// Reads a message written by `fill_upstream` back into a `Sample`.
pub fn read_upstream(reader: upstream::diff_capnp::everything::Reader<'_>) -> Sample {
    let mut sample = Sample {
        bool_field: reader.get_bool_field(),
        int8_field: reader.get_int8_field(),
        int16_field: reader.get_int16_field(),
        int32_field: reader.get_int32_field(),
        int64_field: reader.get_int64_field(),
        uint8_field: reader.get_uint8_field(),
        uint16_field: reader.get_uint16_field(),
        uint32_field: reader.get_uint32_field(),
        uint64_field: reader.get_uint64_field(),
        float32_field: reader.get_float32_field(),
        float64_field: reader.get_float64_field(),
        text_field: reader.get_text_field().unwrap().to_string().unwrap(),
        data_field: reader.get_data_field().unwrap().to_vec(),
        struct_field: None,
        enum_field: match reader.get_enum_field().unwrap() {
            upstream::diff_capnp::Kind::A => SampleKind::A,
            upstream::diff_capnp::Kind::B => SampleKind::B,
            upstream::diff_capnp::Kind::C => SampleKind::C,
        },
        void_list_len: reader.get_void_list().unwrap().len(),
        bool_list: reader.get_bool_list().unwrap().iter().collect(),
        int8_list: reader.get_int8_list().unwrap().iter().collect(),
        int16_list: reader.get_int16_list().unwrap().iter().collect(),
        int32_list: reader.get_int32_list().unwrap().iter().collect(),
        int64_list: reader.get_int64_list().unwrap().iter().collect(),
        uint8_list: reader.get_uint8_list().unwrap().iter().collect(),
        float64_list: reader.get_float64_list().unwrap().iter().collect(),
        text_list: reader
            .get_text_list()
            .unwrap()
            .iter()
            .map(|text| String::from_utf8(text.unwrap().as_bytes().to_vec()).unwrap())
            .collect(),
        data_list: reader
            .get_data_list()
            .unwrap()
            .iter()
            .map(|data| data.unwrap().to_vec())
            .collect(),
        struct_list: reader
            .get_struct_list()
            .unwrap()
            .iter()
            .map(read_upstream)
            .collect(),
        enum_list: reader
            .get_enum_list()
            .unwrap()
            .iter()
            .map(|kind| match kind.unwrap() {
                upstream::diff_capnp::Kind::A => SampleKind::A,
                upstream::diff_capnp::Kind::B => SampleKind::B,
                upstream::diff_capnp::Kind::C => SampleKind::C,
            })
            .collect(),
        int32_list_list: reader
            .get_int32_list_list()
            .unwrap()
            .iter()
            .map(|list| list.unwrap().iter().collect())
            .collect(),
        union_field: match reader.which().unwrap() {
            upstream::diff_capnp::everything::Which::UnionUInt32(value) => {
                UnionField::Uint32(value)
            }
            upstream::diff_capnp::everything::Which::UnionText(text) => {
                UnionField::Text(String::from_utf8(text.unwrap().as_bytes().to_vec()).unwrap())
            }
            upstream::diff_capnp::everything::Which::UnionStruct(inner) => {
                UnionField::Struct(Box::new(read_upstream(inner.unwrap())))
            }
        },
        group_int32: 0,
        group_text: String::new(),
    };
    let group = reader.get_group();
    sample.group_int32 = group.get_group_int32();
    sample.group_text =
        String::from_utf8(group.get_group_text().unwrap().as_bytes().to_vec()).unwrap();
    if reader.has_struct_field() {
        sample.struct_field = Some(Box::new(read_upstream(reader.get_struct_field().unwrap())));
    }
    sample
}

/// The serialized bytes of a fork message with this sample as its root.
pub fn fork_bytes(sample: &Sample) -> Vec<u8> {
    let mut message = capnp_rs::message::Builder::new_default();
    fill_fork(message.init_root(), sample);
    capnp_rs::serialize::write_message_to_words(&message)
}

/// The serialized bytes of an upstream message with this sample as its root.
pub fn upstream_bytes(sample: &Sample) -> Vec<u8> {
    let mut message = capnp_upstream::message::Builder::new_default();
    fill_upstream(message.init_root(), sample);
    capnp_upstream::serialize::write_message_to_words(&message)
}

/// A sample for each seed, with `depth` levels of nested structs.
pub fn samples(count: u64, depth: u32) -> impl Iterator<Item = (u64, Sample)> {
    (0..count).map(move |seed| (seed, Sample::new(depth, seed)))
}
