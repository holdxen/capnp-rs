# 状态

一句话：**能写应用、能与 C++ 互通、能动态读写（含 `AnyPointer` 与 interface）、能用生成码或用运行时拿到
的 capability 发起 RPC；不能加载陌生 schema，不做 RPC level 2+。**

这份文档回答三个问题：现在**能**做什么、**不能**做什么及原因、以及每一项**怎么验证**。
详细历史在 `PLAN.md`，反射的设计取舍在 `DYNAMIC_PLAN.md`。

核对方式：文中每条「有」都在代码里找得到入口（路径或符号），每条「没有」都 grep 过仓库。
文档落后于代码是本项目已经犯过的错，见 §5。

---

## 1. 能做什么

### 消息层

| 能力 | 位置 | 验证 |
|---|---|---|
| 读写任意字段（标量 / 文本 / data / 列表 / 嵌套 struct / union / group） | `capnp::message` | 103 个单元测试；`shapes.capnp` 覆盖每种形状的写后读 |
| **建消息 + 序列化成 bytes 一步完成** | `MessageBuilder::build`（闭包内 `message` 直接当 `&mut Arena`） | `capnp/tests/roundtrip.rs`；`Builder: DerefMut<Arena>` 让 `root.set_x(message, …)` 直接可用 |
| **读一条消息的根 struct** | `MessageReader::new` + `X::Reader::read(&reader, &mut budget)` | `capnpc/tests/generated_code_macro.rs`；`Reader::new` 对单段消息不再分配段表 |
| `List(Struct)` / `List(Text)` / `List(Data)` / `List(Enum)` / `List(Bool)` / `List(Interface)` / `List(List(...))` | `capnp::wire::list_types` | 每种有直接单元测试 + 生成代码端到端 |
| 非零默认值（`value XOR default`） | `StructReader::get_*_masked` | 每种宽度 + C++ 字节对照 |
| 多段消息与 far / double-far 指针（**读**） | `capnp::wire::resolve` | `lists.rs` / `foreign_layout.rs` |
| **多段写**（far pointer、按段上限自动分段） | `Builder::with_segment_limit` + `StructBuilder::write_pointer` | `capnp/tests/multi_segment.rs`；`capnpc/tests/multi_segment.rs` 用 `capnp decode` 独立解码 |
| packed 编解码 | `capnp::serialize_packed` | 与 `capnp convert` 逐字节双向对照 |
| 深拷贝 | `capnp::message::copy` | 跨段 / double-far 列表 |
| **`AnyPointer`（读写）** | `capnp::any` | `AnyPointer::{as_struct, as_list}`、`AnyList::{get_struct, get_pointer, get_data_element}`；写走 `StructBuilder::{set_any_pointer, init_any_pointer_as_struct, set_pointer_list_any_pointer}`，`copy` 层按目标 arena 泛型化。`capnp/tests/any_pointer.rs` |
| **`Orphan` / `Orphanage`（免拷贝搬运，可跨段）** | `StructBuilder::{disown, adopt}`、`Orphanage::{new_orphan_struct, new_orphan_list}` | 只改指针字、对象不动；跨段 adopt 写 far pointer。orphan 是 move-only，未 adopt 就 drop 会清零。`capnpc/tests/orphan.rs` + `capnp/tests/multi_segment.rs` |
| 规范化检查 | `capnp::wire::canonical` | 6 条规则各一测试 |
| **非零的 struct / list 默认值** | `FieldDefault::Pointer` + 生成的 `static` reader | 默认对象作为单段 `static` 消息嵌进生成码，空指针时由 `Reader::from_segments`（`const fn`）读回，不分配也不拷进被读消息。`capnpc/tests/defaults.rs` 编译并运行生成码 |
| 反射：按字段名/索引**动态读写** | `capnp::schema` | 读：动态与静态每类字段一致；写：字节与生成 setter 相同。`Type::{Interface, AnyPointer, Enum}` 各有对应的 `Value` 变体 |
| **枚举的反射**：`Type::Enum(&EnumSchema)`，含合法 code 与名字 | `capnp::schema::{EnumSchema, Enumerant}` | 生成器为每个枚举发 `*_SCHEMA`；`Value::Enum { code, schema }` 读写都走 `u16`。`capnpc/tests/reflect.rs` |
| **字段注解**：`Field::annotations`，值为 `FieldDefault`（scalar 走 bits/bytes，对象走 `static` reader） | `capnp::schema::Annotation` | 生成器把每个注解的 id 与值写进 schema 表；`capnpc/tests/reflect.rs` 读回 `lengthRange((min=1,max=3))` |
| **动态写**：`init_struct` / `init_list` / `set_list_element` / `set_which` | `DynamicStructBuilder` | 逐步填充与一次 `set` 字节一致。`capnpc/tests/reflect.rs` |
| 多文件 schema 一次生成 | `capnpc::CompilerCommand::file()` × N | 解析 4 文件 request（45 个 node）。见 §5「nesting 是深度不是次数」 |

### 代码生成

| 能力 | 验证 |
|---|---|
| struct / enum / interface / union / group / 嵌套列表的 reader 与 builder | `shapes.capnp` 端到端 |
| 生成的 client（构造 `Call`、解析 `Return`）与 server（`Server` trait + 分派） | `hello_world` 双向跑通 |
| `_with_caps`（参数含 capability） | `bidirectional.rs` 真实回调 |
| **接口继承**（`interface B extends(A)`）：`Server: A::Server` 超 trait、`Client::as_a()`、分派按 `Call.interfaceId` 接受全部传递祖先 | `capnpc/tests/inheritance.rs`（真实 `capnp` 编译并调用） |
| **`AnyPointer` 字段**：`get_x` / `has_x` / `set_x` / `init_x_struct` / `init_x_as_struct` / `init_x_as_list` / `init_x_as_struct_list` / `get_x_as_*` | `capnpc/tests/any_pointer.rs` |
| **指针字段的 `disown_x` / `adopt_x`** | `capnpc/tests/orphan.rs` |
| **泛型（单态化）**：每个（泛型节点, 绑定集）生成独立模块 | `capnpc/tests/generics.rs` |
| **根构造函数**：`X::Builder::new_root(&mut message)`，形状取自 schema，无 `init_root_struct(dw, pc)` 的两个魔法数 | `capnpc/tests/generated_code_macro.rs` |
| **方法体的 typed 转换**：`X::Params::Reader::read(&params.reader()?, &mut budget)?` 得 reader；`X::Results::Builder::new_root(&mut message)?` + `Results::from_message(message)`（带 capability 用 `from_message_with_cap_table`）得返回载荷 | `capnp-rpc/examples/{hello_world,calculator}` |
| `generated_code!` 宏 | 真实 crate 带 `build.rs` |
| `capnpc-rust` 插件 | `capnp compile -orust:dir` 直接可用 |

### RPC（level 0 + 1）

bootstrap、call、return、finish、release、resolve（含 `senderPromise`）、disembargo、
promise pipelining（空/非空 transform、return 前到达的调用排队）、双向 capability、
参数回调、tail call（`takeFromOtherQuestion` 与 `resultsSentElsewhere`）。

参数 capability 的所有权按协议区分：handler 只借用参数时 `Return.releaseParamCaps` 为 `true`，
调用方随后释放；handler 把参数里的 capability 存下来时置 `false`，调用方保留。判断靠参数槽的
引用计数（`RetentionProbe`），不需要调用方声明。

**`DynamicClient`**（`capnp_rpc::DynamicClient`）把「运行时才知道 interface id」的 capability 包起来，
用 `Capability::call` 发请求，无需生成码：可以从 `CapTable` 索引取，也可以从 `Results` 的 interface
字段取（`from_results_field`）。这与 C++ 的 `DynamicCapability` 对应。

### 序列化

同步（`capnp::serialize`）、异步分帧（`capnp-futures::read`）、异步 packed
（`PackedRead`/`PackedWrite`）、RPC 传输（`Transport<S>` 泛型 + `TcpTransport`）。

---

## 2. 不能做什么，以及原因

### RPC level 2 / 3 / 4

**不是「我们没做完」，是「协议只给了形状」。**

`rpc.capnp` 里这些级别的参数全是 `AnyPointer`：

```capnp
SturdyRef, ProvisionId, RecipientId, ThirdPartyCapId, JoinResult
```

文件自己说：「All vats in a vat network must agree on these parameters」。各实现必须自定义
地址、认证、密钥方案，没有跨实现的标准可对照。

**C++ 参考实现同样止步于 level 1**（查证于 2026-12）：

- `rpc.c++` 的 `handleMessage` 只分派九种消息，其余走 `default:` 回 `unimplemented`
- third-party 描述符只当 vine 透传，注释直说 `// We don't support third-party caps`
- level 3/4 的标识符只出现在 `VatNetwork` 的模板参数里，从不构造消息

### 运行时加载陌生 `.capnp`

`capnp convert` 那类工具的能力。需要把运行时解析的 schema 转成 `'static` 表，与当前
「schema 是编译期常量表」的设计直接冲突。约 2400 行手写的反射层 + 16000 行
`schema.capnp` 绑定。

### 默认仍是单段（多段写是显式的）

没有 `with_segment_limit` 时，`Arena` 的段上限是 `usize::MAX`：所有对象都在父的 `segment_id`
里 `reserve`，`ensure_segment` 用 `grow_to` 把同一段加长，写出的消息永远只有一个段。

`Builder::with_segment_limit(n)` 打开多段写：新对象放不下就 `add_segment`，从别的段指过来
的指针写成 far pointer——目标段里先放一个 landing pad，pad 里是普通指针，槽位里是
`(Far, segment, pad 位置)`。pad 分配在对象之后，靠有符号 offset 指回对象，所以不需要
double-far。`Orphan` 也跟随这条规则：跨段的 `adopt` 直接写 far pointer，`disown` 会把已有
far pointer 解析回真实段与 body。

默认不开的理由是**可预测**：单段消息更紧凑、段表更小，且既有测试与 canonical 检查都按单段
写。需要大消息或固定段大小时再显式开启。C++ 的默认行为是按分配器增长自动分段，这一差别是
策略选择，不是协议能力差异。

就地扩容（schema evolution 的 `get_struct_at` / `get_list_as`）仍在对象自己的段里搬，可能让
那一段超过上限；上限只约束新分配。

### interface 默认值

schema 语言里写不出 capability 字面量，所以 interface 字段的默认值只能是 null；解析层把它
标成 `Default::Unsupported`，与「没有默认」等价。

### 显式空的 struct / list 默认值（`= ()` / `= []`）

`capnp` 在 request 里用 null 指针表示它们，生成器因此按「无默认」处理。语义相同：null 读出来
就是空 struct / 空 list，而空 struct 的字段再各自套用**自己**的默认值。测试覆盖了这一条
（`e = ()` 读回 `Inner.a = 7`）。

### 非零 struct / list 默认值的表示

默认对象以**它自己的单段消息**嵌进生成码（`const [u8; N]` + `static Reader`），生成访问器与
动态读共用同一份。list 的默认对象在 request 里被 `copy_object_as_root` 包进一个单槽 root
struct（那是 payload 的形状），解析层把包装去掉，让 list 本身成为 root。

### 反射的动态 `init` / `adopt` / `disown`

动态 builder 只有 `set` / `set_field`。`set` 一个 `Value::Struct` 会按目标 schema 分配内联
存储并逐字段写入（`write_struct_into`），所以「先分配后填」的 `init` 对动态写不是必需。

`adopt` / `disown` 在**消息层**已经可用（`Orphan` / `Orphanage`，见 §1），动态层没暴露它们：
缺的是一个「动态 schema 的 orphan 视图」，不是 arena 能力。属于未实现，不是设计冲突。

### flow control

`flowLimit` / `callWordsInFlight` 是协议的可选优化，不影响正确性，代码里没有相关字段。

`stream.capnp` 的 `-> stream` 是客户端侧的流控：空的 `StreamResult`，线上与 `-> ()` 兼容，
作用是让服务端串行交付并按客户端缓冲窗口背压。我们没有实现它，所以 `-> stream` 的接口在
生成后等同于 `-> ()`（能调，但没有背压语义）。

---

## 2.5 与 C++ 实现的逐项对比

对照了 `c%2B%2B/src/capnp/` 的全部源文件（不含测试）。分三类：**有**、**等价但形状不同**、
**没有**。

### 有，且对等

| C++ | 我们 | 备注 |
|---|---|---|
| `layout.c++/h` | `capnp/src/wire/*` | 指针解析、列表、元素尺寸 |
| `arena.c++/h` | `capnp/src/message/arena.rs` | 索引句柄 + 显式 `&mut Arena`：无 `unsafe`、无 `RefCell`、无锁 |
| `message.c++/h` | `message/{reader,builder,struct_*}.rs` | 读写句柄；多段写需显式设段上限（C++ 默认自动分段） |
| `orphan.h` | `message/struct_builder.rs` 的 `Orphan` / `Orphanage` | 只改指针字，不拷贝；跨段 adopt 写 far pointer |
| `any.c++/h` | `capnp/src/any.rs` | 读成 struct/list + 列表元素取值；写经 `set_any_pointer` 跨消息复制。缺 `AnyPointer` 层的 `adopt`/`disown` 入口 |
| `serialize.c++/h` | `serialize.rs` | 二进制分帧 |
| `serialize-packed.c++/h` | `serialize_packed.rs` | packed |
| `serialize-async.c++/h` | `capnp-futures` | 异步读 + `write_queue` |
| `stringify.c++` | `schema::Debug` | 可读打印（只对 dynamic 值） |
| `dynamic.c++/h` | `schema.rs` | 读写都有；缺动态 `adopt`/`disown`、非零指针默认值 |
| `rpc.c++/h` | `capnp-rpc`（约 9.6k 行） | level 0+1 |
| `dynamic-capability.c++` | `capnp_rpc::DynamicClient` | 用运行时 interface id 调用，走同一条 `Capability::call` |
| `rpc-twoparty.*` | `capnp-rpc/src/tcp.rs` | 双端传输 |
| `schema.capnp.*` | `capnpc/src/schema.rs`（1k 行手写） | 只读 `CodeGeneratorRequest` 需要的部分 |
| `blob.h`、`list.h`、`common.h` | 分散在各处 | 类型别名与工具 |

接口继承在 C++ 里靠 `getTransitiveSuperclasses` + 合并的 `dispatchCall`，这里靠
`Server` 的超 trait + 按 `interfaceId` 分支，行为一致。

### 等价但形状不同

| C++ | 我们 | 差异 |
|---|---|---|
| `capability.c++/h` | `capnp-rpc/src/lib.rs` 的 `Capability` trait | 不用 `kj::Own` / `ClientHook` 链；future 由 `async_trait` 装箱 |
| `generated-header-support.h` | `capnp::generated_code!` 宏 + 生成器 | 生成物形状不同 |
| 泛型的模板实例化 | 生成期的**单态化**（每个绑定集一份模块） | 只解析泛型节点自己的参数；引用**外层**参数的字段不解 brand chain，见 §3 |
| `endian.h` | `u16::from_le_bytes` 等 | 直接用标准库 |
| `pointer-helpers.h` | `wire::Pointer` | — |

### 没有

按「对使用者的实际影响」排序：

| 缺什么 | C++ 里的作用 | 影响 | 为什么没做 |
|---|---|---|---|
| **`serialize-text`（`TextCodec`）** | 纯文本格式，供 `capnp encode/decode` 与调试 | 无法与 `capnp` CLI 的文本模式互通 | 属于「工具生态」，与 §2 排除的运行时 schema 同源 |
| **`schema-loader` / `schema-parser`** | 运行时解析 `.capnp`、解析 schema 语言 | 无法实现 `capnp convert` 类工具 | 同 §2 的「运行时加载陌生 `.capnp`」 |
| **`membrane.h` + `membrane.c++`** | 在 capability 之间插入策略层，可拦截/重定向调用 | 无法实现沙箱、权限边界、审计 | 需要 `Capability` 的代理链；是**安全特性**，不是协议特性 |
| **`reconnect.h` + `reconnect.c++`** | 断线后用 `SturdyRef` 重连并恢复 capability | 无法自动重连 | 依赖 level 2（`SturdyRef`），见 §2 |
| **`persistent.capnp`** | `SturdyRef` 的 schema 定义 | 同上 | level 2 |
| **`raw-schema.h` + `schema.c++`** | 运行时可变的 schema 表示 | 与编译期 `'static` 表不同 | 同 schema-loader |
| **动态 orphan 视图** | 动态层 `adopt` / `disown` | 动态写只能拷贝 | 消息层已有 orphan，缺的是接上动态 schema，见 §2 |
| **`pretty-print.h`** | 消息的缩进打印 | `Debug` 有等价能力但没有独立 API | 无独立需求 |

### 上次对比发现的缺口（已修，教训保留）

逐项核对时发现 `schema::Type` **没有 `Interface` 变体**，生成器把 interface 字段与
`List(Interface)` 的元素都降级成 `Type::Void`。后果是动态读一个 interface 字段得到
`Value::Void`，与「该字段不存在」无法区分。

之前「读侧完整」的结论因此是错的，而测试没抓到：断言写的是 `targets.get(0).is_ok()`，
而 `Ok(Value::Void)` 也满足它。

已修：`Type::Interface`、`Value::Capability(u32)`、字段与列表元素两个读取分支、生成器**两处**
映射（`schema_type` 与 `list_element_static`）。测试改为断言具体索引。

同样的形状在本轮又出现一次：`Type` 加 `AnyPointer` 时，`schema.rs`、`codegen.rs`、
`capnpc/schema.rs` 里每个 `match` 都得加分支，漏一个就是字段被静默跳过——靠
`match` 的穷尽性检查抓，不靠人眼。

### 结论

**协议层（消息读写、编码、RPC level 0/1、接口继承、`AnyPointer` 读写）与 C++ 基本对等**，
剩余差异记在 §3。差的是三类周边：

1. **性能特性**：跨段的 orphan 移动（写侧本就单段，代价是消息整体只能一段）
2. **工具生态**：文本格式、运行时 schema（都依赖 schema 在运行时可知）
3. **安全与运维**：membrane、reconnect（后者又依赖 level 2）

第 1 类受写侧单段限制；第 2、3 类需要运行时 schema 或 level 2 —— 那两件事本项目明确排除，
理由见 §2。

## 3. 已知限制

| 限制 | 后果 | 记录位置 |
|---|---|---|
| `segment_limit` 只约束新对象 | 就地扩容可能让某段超过上限；根 struct 也固定在段 0 | `Arena::allocate` |
| 已提交的生成文件仍是旧形状 | 新生成的访问器返回 `capnp::wire::PrimitiveList`，并带 `new_root`；旧文件返回 `ListBody`、也没有 `new_root`。重新生成后签名会变 | `capnpc/src/codegen.rs::primitives_list` |
| 内层泛型引用**外层**参数时不解析 brand chain | 该字段被跳过，schema 表报 `Void` | `capnpc/src/codegen.rs::specialize_node` |
| 动态 capability 的 interface id 由调用方提供 | `capnp::schema::Type::Interface` 不携带接口的 node id，`DynamicClient::from_results_field` 需要显式传入 | `capnp-rpc/src/lib.rs` |
| `Orphan` 只在同一段内 adopt | 写侧单段的直接推论；跨段 orphan 返回 `OutOfBounds` | `StructBuilder::adopt` |
| 多字节 primitive list 无零拷贝 `as_slice` | 逐元素 `from_le_bytes`；`u8`/`i8` 保留零拷贝 | PLAN §1.3 |
| 32 位目标：本机只能 `cargo check` | macOS 没有 i686-linux 链接器；CI 在 Linux 上装 `gcc-multilib` 跑完整测试 | `.github/workflows/ci.yml` |
| 嵌套上限是**深度**，不是指针跟随总次数 | 读路径本身不递归；递归消费者（`copy`、canonicalize）自己带深度。见 §5 | `Budget::nesting_limit` / `copy::Walk` |
| 注解的语义由工具定义 | 反射层只暴露「哪个注解、值是什么」；`lengthRange` 之类要读的人自己解释 | `example/fill_random_values` |
| `source` 布局手写时易错 | body 从「指针后一个 word」起；`Kind::Other = 3`；list 的 `size \| count << 3` | 见 §5 |
| 生成的 `Server` trait 参数/结果仍是擦除类型 | trait 方法签名是 `params: Params` / `-> Result<Results>`，不是上游的 `XxxParams`/`XxxResults`；方法体靠 `X::Params::Reader::read` 与 `Results::from_message` 做类型化，类型错误在运行时而非编译期暴露。上游的 typed 参数同样是 `PhantomData + hook` 的包装，并非运行时真类型 | `capnpc/src/codegen.rs::write_server` |
| 反射的 `Debug` 在无 `alloc` 时只打印类型名与长度 | 格式化文本需要堆 | PLAN §11.6.30 |

---

## 4. 怎么验证

```bash
cargo test --workspace                    # 512 个（含 no_std 的 3 个）
cargo clippy --workspace --all-targets -- -D warnings
cargo miri test -p capnp --lib            # 103 个单元测试（RPC 的 tokio 测试不在其中）
cargo test --doc --workspace              # 4 个可执行文档示例
```

四个 upstream `example/` 的移植各是一个独立 workspace（都要 `capnp` 编译器）：

```bash
(cd example/addressbook && cargo run -- write | cargo run -- read)
(cd example/addressbook_send && cargo run)
(cd example/fill_random_values && cargo run --bin fill_addressbook)
(cd example/fill_random_values && cargo run --bin fill_shapes > /tmp/shapes.svg)
(cd example/wasm-hello-world/wasm-app && cargo build --release --target wasm32-unknown-unknown)
(cd example/wasm-hello-world && cargo run)
```

CI 的 miri job 跑的是 `cargo miri test -p capnp`（含集成测试，不只是 `--lib`）。

特殊组合：

```bash
cargo test -p capnp-nostd-test            # no_std + alloc：3 个（已在上面那行里）
cargo test --manifest-path capnp/tests/no_alloc/Cargo.toml   # 纯 no_alloc：1 个（独立 workspace）
cargo run -p capnp-rpc --example calculator_end_to_end
# hello_world 双向（需 capnp 编译器）：见 capnp-rpc/README.md
```

32 位与 C++ 互操作：

```bash
# 本机（macOS）只能到 check；完整测试在 CI 的 Linux job 上
cargo check --workspace --target i686-unknown-linux-gnu
cargo test --workspace --target i686-unknown-linux-gnu
# C++ 互通：用真实 socket 跑 hello_world，两个方向都返回 "Hello, Rust!"
```

`capnpc` 里走 `CompilerCommand` 的测试要求 `capnp` 在 `PATH` 上（验证过 1.5.0）；找不到时返回
``BuildFailed("the `capnp` executable was not found")``，**不会跳过**。

---

## 5. 这个项目里反复出现的错误类型

记录在此，因为它们对后续维护者的价值高于任何单条测试。

### 手算 wire 布局出错（7 次）

body 从「指针后一个 word」起、`Kind::Other = 3`（不是 2）、list 指针的
`size | count << 3`、`upper` 里 data words 在低 16 位、inline-composite tag 的两半。
**每次都导致测试构造错误，被误认为访问器有 bug。**

规则：需要手写 layout 时，先用临时 example 打印解码结果，或直接从生成器产出的
schema 表复制。**手写 schema 表来测动态读取，测的是算术，不是访问器。**

### 查错仓库

报告某个协议消息「不存在」，实际查的是 C++ 仓库的 `rpc.capnp`，而我们的生成文件来自
capnproto-rust 仓库的版本——后者有 `thirdPartyAnswer @14`（level 3）。

规则：引用「所有版本」时必须说明是哪个仓库的版本。

### 没查证就下结论（2 次）

- 说「我们没有 `dynamic_value`」，实际 `capnp/src/schema.rs` 已有 `DynamicStruct` 与
  366 行测试
- 说「生成的 union builder 是虚构的」，实际它是坏的（不写判别式），但存在

规则：先 grep，再说有没有。

### 文档没跟着代码走

`STATUS.md` 曾同时把三件**已经存在**的事写成「没有」或「做不到」：`Orphan` / `Orphanage`
（`capnpc/tests/orphan.rs` 已有）、泛型单态化（`capnpc/tests/generics.rs` 已有）、
`AnyPointer` 写侧（`set_any_pointer` 已有）。反向也犯过：看到 `Arena::add_segment` 就以为
「支持多段写」，而实际写路径从不调用它、也不生成 far pointer。

规则：功能落地的同一个提交里更新本文件；结论以调用方和测试为准，不以「有这个 API」为准。

### 句柄不携带消息，默认值就读到别的段

primitive list 的 getter 以前返回裸 `ListBody`（`segment_id` + `word_index`），读元素时再由
调用方补一个 `&Reader`。这对「写进本消息再读」是自洽的，但默认值住在生成码的 `static` 段里：
两个消息的 segment 0 互相顶替，元素读出来是另一个消息的字。现在返回
`capnp::wire::PrimitiveList`，把消息和 body 绑在一起。

规则：**任何指向另一个消息的句柄都必须自带那个消息**，否则默认值、`AnyPointer` 解引用和
跨消息视图都会静默读错，而「同一条消息」的测试永远抓不到。

### 写侧也会「指向别的消息」

读侧的 `ListBody` 不带消息，默认值那条已经记过一次。写侧同样有：所有 `set_*_list_element`
都拿一个 `ListBody`，而句柄自己有一个 `segment_id`。单段时两者恒等，多段时就分开了——
`set_primitive_list_element` 曾经用 `self.segment_id` 写元素，于是元素写进了别的段，表面上
「写入成功」，读回来却是零。

规则：**凡是参数里带位置的写入函数，位置里的 `segment_id` 必须优先于 `self.segment_id`**。

### 互斥的 cfg 不报错，只让代码消失

把 `#[cfg(feature = "alloc")]` 加在 `#[cfg(not(feature = "alloc"))]` 的注释块前，整个
impl 静默消失，编译错误指向 50 行外的 derive。

### 把「上限」写成「累计消耗」（nesting 一次）

`Budget` 里原来有一个 `nesting_remaining: i32`，`descend()` 每跟随一个指针就减一、从不归还。
它看起来像「嵌套深度」，实际是「整条消息里跟随指针的总次数」：一个 100 元素的 struct list
每个元素带一个 Text，读到第 61 个就报 `NestingLimitExceeded`。更早暴露的是生成器——`capnp`
编译 4 个 schema 时，request 里各 node 的字段指针加起来远超 64，`capnpc` 直接失败。

上游的语义是**深度**：`StructReader` 自己带 `nesting_limit`，跟随子对象时传 `limit - 1`，
兄弟字段共用同一额度。修法照此：`Budget` 只保留下限值，深度挂在 `ListBody` / `StructReader`
上随句柄传递；递归消费者（`copy` 用 `Walk`）显式带自己的深度。

规则：**名字里有 `remaining` 的计数器，先问它会不会被还回来。** 深度是位置的属性，
不是遍历的消耗。测试要同时覆盖「很多浅字段」和「很深的链」——只测后者的话，两种实现都通过。

### 结构体字段的编号 ≠ 指针槽号（注解一次）

`schema.capnp` 的 `Annotation` 声明是 `id @0`、`value @1`、`brand @2`。指针槽按**声明顺序**
分配，所以 `value` 在槽 0、`brand` 在槽 1。按「编号当槽号」读，拿到的是 `brand`——通常是
null，于是每个注解都读成零值，而且「成功」了。

发现方式：把 `$Fill.lengthRange((min=0.01, max=0.95))` 生成出来，两个数都是 0；再用临时程序
打印 raw pointer slot 才看清 `which=16`（struct）在槽 0。

规则：**手写 wire 槽位前，先打印一次真实解码**（§5 开头那条），尤其是 union/group 嵌套的
schema 结构。

### 测试只验证「自洽」，不验证「与外部标准一致」

十轮里发现的问题大多是这个形状：动态 vs 静态、生成的 builder vs 手写 wire、异步 packed
vs C++ 字节、`no_std` vs `std`。**「自己写、自己读」的测试对「两端一致地写错」完全无效。**