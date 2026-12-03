# `dynamic_value` 方案

## 0. 状态（已实现部分）

这份文档原本是计划。实施后的实际情况与它有几处不同，记在这里以免读者按计划去理解现状：

| 计划中的项 | 现状 |
|---|---|
| `dynamic_value` 模块 | **不需要新建**：`capnp::schema` 里已有 `Value` / `DynamicStruct` / `ListValue` / `read_root` |
| `dynamic_struct` / `dynamic_list` | 同上，已存在 |
| `Field` 补 `default` | ✅ 已做（§3） |
| `stringify` | ✅ 已做：`DynamicStruct` / `ListValue` 手写 `Debug`，打印字段而非 word 索引 |
| union 处理 | ✅ 已做：`get_field` 检查判别式，非活跃成员报 `BuildFailed` |

**指针默认值**（text/data）也已完成：`FieldDefault::Bytes(&'static [u8])` 把字节直接嵌
进表 —— 表是 `'static` 数据，装不下一条消息，但装得下字面量。动态读取在指针为空时返回它，
与生成代码的 `b"unset"` 行为一致。

### 读完整，写没有

`dynamic` 的**读**能力是完整的：`read_root` → `DynamicStruct::get` / `get_at` /
`get_field` → `Value`，覆盖 `Type` 的每一个变体（17 个 `read_element` 分支），
`ListValue` 能读每一类元素（struct / text / data / enum / bool / float / 整数 /
capability / 嵌套列表），`Debug` 打印字段，`no_std` 下也可用。

**动态写已实现**（`DynamicStructBuilder`）：`set` / `set_field`，按名字或按字段，
标量 / 文本 / data / struct / group / capability / list 全部覆盖。

不做的两项，各有原因：

- **`init`**（先分配、后填）：生成代码需要它，动态写的典型用法是一次性 `set`。需要分开
  两次时才值得加。
- **`adopt` / `disown`**（免拷贝搬运）：依赖 `Orphan`，即 arena 支持「无主对象」。

写侧的正确性用**字节对照**验证：同一组字段由动态路径和生成 setter 各写一次，
`to_bytes()` 必须逐字节相同。

动态写需要的机制和读对称：按 `Field.ty` 分派到 `set_u16_masked` / `set_text` /
`init_struct` / `init_list`，加上 union 判别式选择。**没做的原因是需求**：写侧的价值在于
「按名字构造消息」，而生成代码已经提供了类型安全的构造，`Cap'n Proto` 的动态写主要用于
schema 未知的工具（那正是本方案排除的 §6）。

## 0. 结论先行

| 问题 | 答案 |
|---|---|
| 我们能实现吗 | 能 |
| 需要先改什么 | `capnp::schema::Field` 缺 `default` 字段，必须补 |
| 最小可用版本多大 | 约 700 行（只读，不含 Builder） |
| 完整版本多大 | 约 1400 行（读写，含 List/Struct 递归）；**实际交付约 700 行，只有读** |
| 要运行时加载陌生 `.capnp` 吗 | 这不是本方案的范围，见 §6 |

## 1. 目标与非目标

### 目标

在**编译期已生成代码的类型**上做动态访问：

```rust
// 一个 shapess 消息，事前不知道它有哪些字段
let shapes = dynamic_struct::Reader::new(root, &shapes_capnp::SHAPES_SCHEMA);
let n = shapes.get_named("u16Default", &mut budget)?;   // -> dynamic_value::Reader::UInt16(1000)
```

用途：

- 通用消息检查器（校验、diff、断言）
- 日志与调试：打印任意生成类型的可读内容
- schema 驱动的测试工具（按字段名批量生成断言）

### 非目标

- **运行时加载陌生 `.capnp`**（`capnp convert` 那种）。本方案只处理编译期已知的 schema。
- `Capability` 的调用（上游也只做成 stub）。
- 非零复合类型默认值（list/struct/interface）——我们的 `Default` 本来就不支持，见 §5。

## 2. 现有零件盘点

方案能成立，是因为需要的零件已经有了八成：

| 需要 | 现状 | 位置 |
|---|---|---|
| 按 offset 读任意宽度、带默认值 | ✅ 全有 | `StructReader::get_u8/u16/u32/u64_masked`、`get_f32/f64_masked`、`get_bool_field_mask` |
| 按 offset 写任意宽度、带默认值 | ✅ 全有 | `StructBuilder::set_*_masked` |
| 读指针字段（struct/text/data/list） | ✅ 全有 | `get_struct`、`get_text`、`get_data`、`get_primitive_list` 及各 typed list |
| 判别式 | ✅ | `get_u16` / `set_u16` on `discriminant_offset` |
| 类型描述 | ✅ | `capnp::schema::{Type, StructSchema, Field}` |
| 生成器产出 schema 表 | ✅ | `codegen::write_schema_table` |
| 预算参数 | ✅ | 所有指针访问都带 `&mut Budget` |

**唯一缺的**：`Field` 没有 `default`。见 §3。

## 3. 前置改造：`Field` 补 `default`

### 问题

```rust
// capnp/src/schema.rs —— 现在
pub struct Field {
    pub name: &'static str,
    pub offset: u32,
    pub ty: Type,
    pub discriminant: Option<u16>,   // 没有 default
}
```

而动态读必须知道默认值：

```rust
// 生成代码里今天长这样（因为生成器知道 mask）
self.reader.get_u16_masked(1, 1000u16)
// 动态访问只能这样
self.reader.get_u16_masked(field.offset, field.default_mask())
```

实测确认：`shapes_capnp.rs` 里 `u16Default` 的 schema 条目 **不含 1000**。不补这个，
动态访问会把每个非零默认值字段读成它的默认值——一种静默错读，比读不到更糟。

### 改法

```rust
// capnp/src/schema.rs
pub enum FieldDefault {
    /// No default, or the zero value: no mask needed.
    Zero,
    /// The wire bits of a non-zero default, already reduced to the field's width.
    Bits(u64),
}

pub struct Field {
    pub name: &'static str,
    pub offset: u32,
    pub ty: Type,
    pub discriminant: Option<u16>,
    /// The field's declared default, as `value XOR default` needs it.
    pub default: FieldDefault,
}
```

生成器在 `write_schema_table` 里发射它。`capnpc` 侧的 `schema::Default` **已经有全部
需要的值**（`Int8..UInt64`、`Bool`、`Float32/64`、`Text`、`Data`、`Enum`），只是现在只
用于生成 `_masked` 表达式。新加一个「把 `Default` 折成 `u64`」的函数，复用
`int_mask` / `float_mask` 的现有逻辑。

**只改 schema 表，不改生成代码的访问器**——两者并存，互不影响。

工作量：约 80 行（`capnp` 定义 + `capnpc` 发射 + 测试）。

## 4. 主体设计

### 4.1 `dynamic_value`

```rust
// capnp/src/dynamic_value.rs
#[derive(Clone, Copy, Debug)]
pub enum Reader<'a> {
    Void,
    Bool(bool),
    Int8(i8), Int16(i16), Int32(i32), Int64(i64),
    UInt8(u8), UInt16(u16), UInt32(u32), UInt64(u64),
    Float32(f32), Float64(f64),
    Text(&'a [u8]),
    Data(&'a [u8]),
    Struct(dynamic_struct::Reader<'a>),
    List(dynamic_list::Reader<'a>),
    /// A capability table index: resolving it to something callable is the RPC
    /// layer's business, same as `StructReader::get_capability`.
    Capability(u32),
}
```

`Builder` 同构，但每一项都是 `&mut` 访问的句柄：

```rust
pub enum Builder<'a> {
    Void,
    Bool(bool), ...,
    Struct(dynamic_struct::Builder<'a>),
    List(dynamic_list::Builder<'a>),
    Capability(u32),
}
```

**设计要点**：`Reader` 是 `Copy` 的（除了 struct/list 内部持有 `StructReader`/`ListBody`，
它们也是 `Copy`）。这让递归访问不需要分配。

### 4.2 `dynamic_struct`

```rust
pub struct Reader<'a> {
    reader: StructReader<'a, 'a>,
    schema: &'static StructSchema,   // 注意：'static，与 §3 一致
}

impl<'a> Reader<'a> {
    pub fn new(reader: StructReader<'a, 'a>, schema: &'static StructSchema) -> Self;
    pub fn schema(&self) -> &'static StructSchema;

    /// By declaration index — the cheap path.
    pub fn get_at(&self, index: usize, budget: &mut Budget) -> Result<dynamic_value::Reader<'a>>;

    /// By name — for tools that only have the schema text.
    pub fn get_named(&self, name: &str, budget: &mut Budget) -> Result<dynamic_value::Reader<'a>>;

    /// Which union member is active, if the struct has a union.
    pub fn which(&self) -> Option<(&'static Field, u16)>;

    /// Whether a pointer field is set (absent for data fields, which always read).
    pub fn has(&self, index: usize) -> bool;

    /// The struct's own fields, for iteration.
    pub fn fields(&self) -> &'static [Field];
}
```

**核心实现**（`get_at`）：按 `field.ty` 分派，**直接从 §2 的现有访问器读**：

```rust
match (&field.ty, field.default) {
    (Type::Bool, FieldDefault::Bits(b)) => Ok(Reader::Bool(
        self.reader.get_bool_field_mask(field.offset as usize, b != 0),
    )),
    (Type::UInt(16), FieldDefault::Bits(m)) => Ok(Reader::UInt16(
        self.reader.get_u16_masked(field.offset as usize, m as u16),
    )),
    (Type::UInt(16), FieldDefault::Zero) => Ok(Reader::UInt16(
        self.reader.get_u16(field.offset as usize),
    )),
    // 有符号：先按无符号宽度读，再转换
    (Type::Int(16), FieldDefault::Bits(m)) => Ok(Reader::Int16(
        self.reader.get_u16_masked(field.offset as usize, m as u16).cast_signed(),
    )),
    ...
    (Type::Struct(schema), _) => Ok(Reader::Struct(
        dynamic_struct::Reader::new(
            self.reader.get_struct(field.offset as usize, budget)?, schema,
        ),
    )),
    (Type::List(element), _) => Ok(Reader::List(
        dynamic_list::Reader::new(
            self.reader.get_primitive_list(field.offset as usize, budget)?, element, msg,
        ),
    )),
}
```

**group 的处理**：`Type::Group(schema)` 不跟指针，用**同一个** `StructReader` 换 schema：

```rust
(Type::Group(inner_schema), _) => Ok(Reader::Struct(
    dynamic_struct::Reader::new(self.reader, inner_schema),   // 同一个 reader！
)),
```

这是我们的 `schema.rs` 注释里已经写明的规则（group 共享父存储），动态访问必须遵守。

**union 的处理**：读 `discriminant_offset` 处的 u16，与 `field.discriminant` 比较；
`get_at` 遇到非活跃成员时返回当前活跃的那个，或报错。上游的做法是 `get` 时
`assert_eq!` 后再查，我们选择**返回错误**而不是 panic——我们的错误约定是
「不 panic」。

### 4.3 `dynamic_list`

```rust
pub struct Reader<'a> {
    body: ListBody,
    element: &'static Type,
    msg: &'a Reader<'a>,   // 为了解析元素指针
}

impl<'a> Reader<'a> {
    pub fn new(body: ListBody, element: &'static Type, msg: &'a Reader<'a>) -> Self;
    pub fn len(&self) -> usize;
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<dynamic_value::Reader<'a>>;
}
```

实现是**已有 typed list 的分派**：`Type::UInt(8)` 走 `as_bytes`，`Type::Struct(s)`
走 `StructList`，`Type::Text` 走 `TextList`，等等。这些全部已存在，`dynamic_list` 只做
「按 `Type` 选择哪一个」。

### 4.4 `stringify`

上游有 `stringify.rs`（178 行），给 `DynamicValue::Reader` 实现 `Debug`：

```rust
let shapes = dynamic_struct::Reader::new(root, &SHAPES_SCHEMA);
println!("{shapes:?}");
// Shapes { u8Field: 0, i32Field: 0, ... names: [], ... }
```

这是**最容易看到价值**的一块，也最便宜（纯格式化，无新逻辑）。建议纳入首发。

## 5. 与现有 `Default` 的关系

`capnp::schema` 现在没有 `Default` 枚举——`capnpc::schema::Default` 有，但那个只在
生成期存在。§3 引入的 `FieldDefault` 是**运行期**的极简版本，只有 `Zero` / `Bits(u64)`。

故意不带 `Text` / `Data`：指针字段的默认值是**另一条消息里的对象**，动态访问要读它就得
在 schema 表里嵌入一个消息片段。生成代码今天用字节字面量直接嵌入，动态访问要复制同一套
机制。这一项列为**后续**，不在首发：`Text`/`Data` 的非零默认值在真实 schema 里很少见，
而处理它需要 schema 表持有 `&'static [u8]` 加一个迷你消息读取器。

## 6. 明确不在范围

**运行时加载陌生 `.capnp`**：需要 `schema.capnp` 的绑定（16000 行生成代码）加一个
「把 `CodeGeneratorRequest` 转成 `'static` 表」的步骤——后者本质上要求泄漏内存或引入
生命周期参数，与我们 `'static` 的 schema 表冲突。这是独立的一档工作，本方案不做。

## 7. 实施顺序与验收

| 步 | 内容 | 行数 | 验收 |
|---|---|---|---|
| 1 | `Field` 补 `default`，生成器发射 | ~80 | 现有 427 个测试不变；新增一条：`u16Default` 的 schema 条目含 1000 |
| 2 | `dynamic_value::Reader` + `dynamic_struct::Reader`（标量 + text/data） | ~300 | 读 `shapes_capnp` 的每个标量字段，与 `get_*` 结果一致 |
| 3 | 嵌套 struct / group | ~100 | group 用同一个 reader，断言不跟指针 |
| 4 | `dynamic_list` | ~250 | 每种元素类型读一遍 |
| 5 | `stringify`（`Debug`） | ~150 | 打印 shapes 消息，人工检查可读 |
| 6 | union | ~80 | `which()` 一致；非活跃成员报错而非 panic |
| 7 | `Builder`（可选） | ~400 | 写后读回，与生成 setter 一致 |

第 1–5 步是**首发范围**（约 880 行），能覆盖「读并打印任意生成类型」这个主要用途。
第 6–7 步可以后续追加。

## 8. 风险与取舍

**风险一：schema 表体积**。每个 struct 多一个 `default` 字段，`Type::UInt(16)` + `FieldDefault::Bits(1000)` 约 24 字节。对一个有几百个字段的项目，schema 表增大几 KB——可忽略，但值得测一次生成产物的体积变化。

**风险二：两套字段描述的重复**。`capnp::schema::Field`（运行期）与 `capnpc::schema::Field`（生成期）现在是两份，字段名相似但内容不同。§3 让它更像了。这是有意的：生成期的 `Field` 承载 `String`、`Vec<u8>`，不能进 `'static` 表。

**风险三：`'static` 的约束**。动态访问要求 schema 是 `&'static StructSchema`，即只能用于**本 crate 生成过代码**的类型。跨 crate 使用时，schema 表是通过生成的 `pub static` 拿到的，仍然满足。这一点要写进文档，否则使用者会以为能传给任意 schema。

**取舍：不做 `downcast`**。上游有 `downcast<T: Introspect>` 把 `DynamicValue` 转回生成的类型。这对我们没有意义——生成类型的 `Reader` 可以直接构造，不需要中转。省掉约 100 行和一堆 trait 机制。

## 9. 与 D8 的一致性

动态访问不进 `capnp` 的读路径之外的东西：不引入锁、不引入原子、不引入 `unsafe`。
`schema` 表是 `&'static` 常量，`Reader` 仍是 `Copy`。`unsafe_code = "forbid"` 继续有效。

这条要在实现时验证，因为「运行时按类型分派」很容易被引诱用 `transmute`。
