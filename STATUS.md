# 状态

一句话：**能写应用、能与 C++ 互通、能动态读取；不能加载陌生 schema，不做 RPC level 2+。**

这份文档回答三个问题：现在**能**做什么、**不能**做什么及原因、以及每一项**怎么验证**。
详细历史在 `PLAN.md`，反射的设计取舍在 `DYNAMIC_PLAN.md`。

---

## 1. 能做什么

### 消息层

| 能力 | 位置 | 验证 |
|---|---|---|
| 读写任意字段（标量 / 文本 / data / 列表 / 嵌套 struct / union / group） | `capnp::message` | 420+ 测试；`shapes.capnp` 覆盖每种形状的写后读 |
| `List(Struct)` / `List(Text)` / `List(Data)` / `List(Enum)` / `List(Bool)` / `List(Interface)` / `List(List(...))` | `capnp::wire::list_types` | 每种有直接单元测试 + 生成代码端到端 |
| 非零默认值（`value XOR default`） | `StructReader::get_*_masked` | 每种宽度 + C++ 字节对照 |
| 多段消息与 far / double-far 指针（**读**） | `capnp::wire::resolve` | `lists.rs` / `foreign_layout.rs` |
| packed 编解码 | `capnp::serialize_packed` | 与 `capnp convert` 逐字节双向对照 |
| 深拷贝 | `capnp::message::copy` | 跨段 / double-far 列表 |
| 规范化检查 | `capnp::wire::canonical` | 6 条规则各一测试 |
| 反射：按字段名/索引**动态读** | `capnp::schema` | 动态与静态在每类字段上一致；23 条 shapes 端到端 |

### 代码生成

| 能力 | 验证 |
|---|---|
| struct / enum / interface / union / group / 嵌套列表的 reader 与 builder | `shapes.capnp` 21 条端到端 |
| 生成的 client（构造 `Call`、解析 `Return`）与 server（`Server` trait + 分派） | `hello_world` 双向跑通 |
| `_with_caps`（参数含 capability） | `bidirectional.rs` 真实回调 |
| `generated_code!` 宏 | 真实 crate 带 `build.rs` |
| `capnpc-rust` 插件 | `capnp compile -orust:dir` 直接可用 |

### RPC（level 0 + 1 完整）

bootstrap、call、return、finish、release、resolve（含 `senderPromise`）、disembargo、
promise pipelining（空/非空 transform、return 前到达的调用排队）、双向 capability、
参数回调、tail call（`takeFromOtherQuestion` 与 `resultsSentElsewhere`）。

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

**C++ 参考实现同样止步于 level 1**（2026-12 查证）：

- `rpc.c++` 的 `handleMessage` 只分派九种消息，其余走 `default:` 回 `unimplemented`
- third-party 描述符只当 vine 透传，注释直说 `// We don't support third-party caps`
- level 3/4 的标识符只出现在 `VatNetwork` 的模板参数里，从不构造消息

### 运行时加载陌生 `.capnp`

`capnp convert` 那类工具的能力。需要把运行时解析的 schema 转成 `'static` 表，与当前
「schema 是编译期常量表」的设计直接冲突。约 2400 行手写的反射层 + 16000 行
`schema.capnp` 绑定。

### 多段消息的**写**

`Builder` 总是单段（`Arena::reserve` 只在给定段内增长，从不新建）。读侧完整支持多段。
这是**未实现**而非缺陷：没有场景要求它，且 C++ 的实现也会在容量不足时新建段——若将来
需要，是独立的一块工作。

### 非零的 struct / list / interface 默认值

`schema::Default` 报 `Unsupported`，生成器拒绝而非写零。文本与 data 的默认值**已支持**
（`FieldDefault::Bytes`）。

### 反射的动态**写**

`capnp::schema` 只有读：`read_root` → `DynamicStruct::get` → `Value`。没有
`DynamicStruct::Builder`、`set` / `init`，也没有 `Value` 的 builder 变体。

写侧的价值在于「按名字构造消息」，而生成代码已提供类型安全的构造；Cap'n Proto 的动态写
主要用于 schema 未知的工具，那正是本项目排除的范围（见上一节）。**未实现，非缺陷。**

### flow control

`flowLimit` / `callWordsInFlight` 是协议的可选优化，不影响正确性。

---

## 3. 已知限制

| 限制 | 后果 | 记录位置 |
|---|---|---|
| 多字节 primitive list 无零拷贝 `as_slice` | 逐元素 `from_le_bytes`；`u8`/`i8` 保留零拷贝 | PLAN §1.3 |
| 32 位目标只能编译验证 | macOS 无 i686-linux 链接器；CI 需在 Linux 上跑 | PLAN §5.3 |
| `source` 布局手写时易错 | body 从「指针后一个 word」起；`Kind::Other = 3`；list 的 `size \| count << 3` | 见 §5 |
| 反射的 `Debug` 在无 `alloc` 时只打印类型名与长度 | 格式化文本需要堆 | PLAN §11.6.30 |

---

## 4. 怎么验证

```bash
cargo test --workspace          # 439 个测试
cargo clippy --workspace --all-targets
cargo +nightly miri test -p capnp --lib      # 102 个（RPC 的 tokio 测试在 Miri 下排除）
cargo test --doc --workspace    # 4 个可执行文档示例
```

特殊组合（各自独立 workspace，需分别执行）：

```bash
cd capnp/tests/nostd      && cargo test        # no_std + alloc：3 个
cd capnp/tests/no_alloc   && cargo test        # 纯 no_alloc：1 个
cd capnp/examples/addressbook            && cargo run
cd capnp-futures/examples/serialize      && cargo run
cargo run -p capnp-rpc --example calculator_end_to_end
# hello_world 双向（需 capnp 编译器）：见 examples/README
```

32 位与 C++ 互操作：

```bash
cargo check --workspace --target i686-unknown-linux-gnu
# C++ 互通：用真实 socket 跑 hello_world，两个方向都返回 "Hello, Rust!"
```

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

### 互斥的 cfg 不报错，只让代码消失

把 `#[cfg(feature = "alloc")]` 加在 `#[cfg(not(feature = "alloc"))]` 的注释块前，整个
impl 静默消失，编译错误指向 50 行外的 derive。

### 测试只验证「自洽」，不验证「与外部标准一致」

十轮里发现的问题大多是这个形状：动态 vs 静态、生成的 builder vs 手写 wire、异步 packed
vs C++ 字节、`no_std` vs `std`。**「自己写、自己读」的测试对「两端一致地写错」完全无效。**
