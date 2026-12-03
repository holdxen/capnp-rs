# capnp-rs 重写计划书

> 状态：草案 v1 · 2026-12-02
> 目标仓库：[capnp-rs](/Users/zhouguiqing/Documents/Code/Rust/capnp-rs)
> 参照实现：[capnproto-rust 0.28.3](/Users/zhouguiqing/Documents/Code/Rust/capnproto-rust)（下文简称"上游"）

---

## 0. 结论（2026-12-03）

这份文档最初是计划书，现在是结论书。**下面的内容按文档顺序记录设计与实证，本节是
唯一需要先读的部分。**

### 0.1 做到了什么

| 判据 | 结果 |
|---|---|
| 全 safe Rust | `unsafe_code = "forbid"` 于 workspace 级；四个 crate 零 `unsafe` |
| 消息读写无锁 | `capnp` 全 crate 零 `Mutex`/`RwLock`/`Atomic`；预算由调用方持有 |
| 读侧 `Send + Sync` | 编译期断言覆盖全部公开读句柄；多线程共享读有测试 |
| 零拷贝读取 | text / data / u8 list 直接返回 segment 切片，不分配 |
| wire 格式互通 | **与 C++ 官方向两个方向都跑通** `Hello, Rust!`；8 个 C++ 布局字节级对照测试 |
| 恶意输入 | 15 个 `malicious.rs` 用例 + Miri 全绿（`capnp` 102 个测试，workspace 433） |
| RPC | level 1 完整，含 `Resolve`/`senderPromise`、pipelining、双向 capability、参数回调、tail call |
| 代码生成 | reader / builder / client / server + `capnp` 插件 + `generated_code!` 宏，真实 schema 全绿 |
| 反射 | 生成器发射 `StructSchema` 表（含字段默认值），`schema::read_root` 按名字/索引动态读取；`Debug` 打印字段而非 word 索引 |
| `no_std` | `no_std + alloc` 与纯 `no_alloc` 读侧两条轨道都通过 |
| packed | 同步与异步（`PackedRead`/`PackedWrite`）双向；与 C++ 逐字节对齐（§11.10.10） |
| 性能 | 混合读 1.06x 上游；RPC 往返 11.7 µs（本地）/ 33.5 µs（socket） |

规模：**361 个测试**（capnp 171 / capnpc 40 / capnp-futures 21 / capnp-rpc 126），
4 个 crate，全部 clippy `--all-targets` 零警告。

### 0.2 边界在哪

| 边界 | 性质 |
|---|---|
| RPC 只到 **level 1** | 协议允许；`Provide`/`Accept`（level 3）、`Join`（level 4）、`SturdyRef`（level 2）与 `Disembargo.accept` 回 unimplemented。level 0 与 level 1 的消息**全部实现**（§11.10.9 是对照表） |
| builder 句柄非 `Send` | **语义不可能**：写侧句柄带 arena 引用（§8.2） |
| 多字节 list 无零拷贝 | safe Rust 无法表达 `&[u8] -> &[T]` 的对齐断言（§1.3） |
| RPC 层有锁 | 由用户显式授权的例外（D8），且锁从不跨 `.await`（§11.10.1） |
| Miri 覆盖不含 tokio 测试 | Miri 构造不出 I/O reactor（§11.9） |
| 纯常量索引读 4.8x 上游 | 那衡量优化器能删多少工作；safe 读不可折叠（§12） |

**前四项是范围，不是欠账。** 每一条在设计期就写下了理由，不是事后解释。

### 0.2.1 与上游的 API 面（三个 crate 已逐个核对）

功能缺失不是靠猜测找的，是照着上游的模块清单逐项比对的（§11.10.12、§11.10.13）：

| crate | 比对结果 |
|---|---|
| `capnp-futures` | 异步 packed 读写缺失 —— **已补** |
| `capnpc` | `generated_code!` 宏与 `CompilerCommand` 根导出缺失 —— **已补** |
| `capnp-rpc` | `BrokenCap` 缺失 —— **已补**；`RpcSystem`/`VatNetwork`/`twoparty`/`auto_reconnect` 是**架构差异**（两方连接 vs vat 网络），不补 |
| `capnp` | 多数是模块组织差异（`wire::list_types` 对上十几个 `*_list` 模块）；`serialize` 缺一个 `try_read_message` 语义 —— **已补** |

补的过程中有两个领域暴露了真 bug：异步 packed 的 `0xff` tag 歧义与 `Pending` 时丢
数据（§11.10.11）；framing 算术两处分歧与 null 指针的五处 `NotAList`（§11.10.4、
§11.10.5）。`generated_code!`、`CompilerCommand` 根导出、`BrokenCap` 与
`try_read_message_from_flat_slice` 是纯功能补充，没有伴随缺陷。

### 0.3 这个项目最值得记的一件事

计划书列了 9 个阶段、30 项判据。**真正发现的问题，绝大多数不在计划里**——它们
只在「用真实对端、真实字节、真实运行」时才暴露：

- C++ 发的 `Disembargo` 只有一个数据 word，`context` 是 group 共享父存储——按 schema
  行的位置推断偏移会写到段外（§15）。
- `releaseParamCaps` 默认 true 且 `value XOR default` 编码，写逻辑 `false` 会被读成
  `true`，导致每次带回调的调用泄漏一个 export（§11.10.2）。
- null 指针读成 list 时，**五个访问器各自报 `NotAList`**——因为每个都写了自己的宽度
  检查，没有一个考虑「空」的情况（§11.10.5）。
- `next_outbound` 从排空结果里只取第一个帧，其余丢弃——单帧测试全绿，突发时静默丢数据。

共同形状：**代码各自正确、放在一起才显出错**。计划书的判据抓不住它们，因为判据是
「这个功能有没有」，而缺陷在「两个功能相遇时」。

补一句关于**方法**的：后期几轮我改成「照着上游模块清单机械比对」，命中率明显高于
凭记忆提方向。同一时期凭记忆提出的两次（「`capnp-futures` 没有写路径」「异步写会多
一次拷贝」）都错了——前者实际有，后者实际没有那一次拷贝。清单比记忆可靠。

## 1. 目标与非目标

### 1.1 要达成的（按优先级排序）

| # | 目标 | 可验证的判据 |
|---|---|---|
| G1 | **全 safe Rust**：`unsafe_code = "forbid"`，无裸指针 | workspace lint + CI 中 `cargo geiger` 输出为 0 |
| G2 | **无锁** | 源码中 `Mutex`/`RwLock` 出现次数 = 0 |
| G3 | **本项目代码无原子**（依赖内部的标准同步原语不算，见 §11.1） | 源码中 `Atomic*` 与 `Mutex`/`RwLock` 出现次数 = 0 |
| G4 | **读侧句柄 `Send + Sync`**（写侧句柄不可能，见 §8.2） | 编译期 `assert_send_sync::<T>()` 覆盖全部读侧公开句柄 |
| G5 | **一条消息可被任意多线程并发只读** | 多线程共享读测试 |
| G6 | **零拷贝读取**（struct/text/data/list/capability） | 读 text 不分配，`&[u8]` 直接来自 segment |
| G7 | **wire 格式与上游完全互通** | 双向交叉测试：上游写 → 我们读；我们写 → 上游读 |
| G8 | **对恶意输入不 panic、不 UB** | 移植上游全部 20 个安全回归测试 + fuzz |

### 1.2 明确不做的

| 项 | 理由 |
|---|---|
| 与上游 API 逐字兼容 | 上游 API 形状（裸指针句柄、`Cell` 预算）正是要改的；兼容与 G1–G4 直接冲突 |
| RPC 层的"无锁" | 见 §7.3，语义上不可能 |
| 与 C++ 实现共用 `.capnp` 之外的任何代码 | — |
| `no_std` 作为首发目标 | 先稳定 std 版本；`no_std` 在阶段 9 作为可选轨道（架构上已预留：不依赖 alloc 的部分在 §6.3） |

### 1.3 三条硬约束（已知不可绕过的取舍）

这三条是此前实测/推演得出的结论，必须在设计期就接受，而不是实现时才发现：

1. **多字节 primitive list 失去零拷贝 `as_slice`**
   `&[u8] -> &[T]` 需要断言对齐，safe Rust 无法表达。方案：逐元素 `from_le_bytes`，或暴露 `&[u8]`。单字节元素（`u8`/`i8`）可保留零拷贝。

2. **builder 无法同时"全 safe + 零拷贝可写视图 + 别名句柄"**
   必须 `RefCell` 索引化 arena，代价是失去 `as_bytes_mut() -> &'a mut [u8]`。方案见 §8.2 的选项 C。

3. **RPC 层不能既无锁又 `Send`**
   capability 是共享引用计数句柄。方案见 §7.3。

---

## 2. 上游现状基线（工作量与风险的度量）

手写代码行数（已排除 `*_capnp.rs` 生成代码）：

| crate | 手写 | 生成 | 说明 |
|---|---|---|---|
| `capnp` | 17,194 | 16,031 | 核心难点全在 `private/layout.rs`（4,044 行） |
| `capnpc` | 4,065 | — | 代码生成，`codegen.rs` 3,051 行 |
| `capnp-futures` | 1,968 | — | packed 编解码占大头 |
| `capnp-rpc` | 7,327 | 11,347 | 状态机 `rpc.rs` 4,246 行 |
| **合计** | **30,554** | **27,378** | |

`capnp` 手写部分的模块分布（决定实现顺序）：

```
private/layout.rs     4044  ← wire 格式核心，unsafe 集中地
serialize.rs          1136  ← 段表读写、flat-slice 读取
message.rs            1063  ← Builder/Reader/Allocator
dynamic_struct.rs      812  ← 运行时反射
schema.rs              698
serialize_packed.rs    668  ← 已在上游改为 0 unsafe，可直接借鉴
private/arena.rs       623
capability.rs          492
primitive_list.rs      414  │ dynamic_list.rs 414 │ introspect.rs 358
text.rs                351  │ struct_list.rs 331   │ list_list.rs 322
any_pointer.rs         311  │ capability_list.rs 303 │ enum_list.rs 301
text_list.rs           287  │ traits.rs 269        │ data_list.rs 249
any_pointer_list.rs    214  │ io.rs 198
```

**风险判断**：`layout.rs` 的 4,044 行里，真正难的部分是*指针跟随与边界校验*（约 1,200 行有效逻辑），其余是重复的读写分支。safe 重写后代码量预计下降 15–25%，因为 `unsafe` 前置条件注释、`ptr.add()` 模式、以及为绕开 stacked-borrows 而做的绕路（上游有两处注释明确说"改成 `ptr` 而非 `&self` 是为了避开 miri 的 stacked borrows 报错"）都会消失。

---

## 3. 阶段划分总览

共 9 个阶段。每个阶段结束时 CI 必须全绿，且**不允许留"先让它编译过"的 unsafe 后门**（lint 会直接拒绝）。

| 阶段 | 内容 | 产出 | 依赖 |
|---|---|---|---|
| P0 | 地基搭建 | workspace + lint + CI + 测试脚手架 | — |
| P1 | wire 解码内核 | 段表、指针跟随、边界校验、标量读 | P0 |
| P2 | 列表与文本 | struct/text/data/primitive list 读 | P1 |
| P3 | 恶意输入加固 | 移植上游 20 个回归测试 + fuzz | P2 |
| P4 | 写入路径 | RefCell arena、builder 句柄、序列化 | P2 |
| P5 | 代码生成 | `capnpc` 替代品 + edition 测试矩阵 | P4 |
| P6 | 运行时反射 | dynamic / introspect / schema | P2 |
| P7 | 异步 I/O | `capnp-futures`，含 packed 编解码 | P4 |
| P8 | RPC | capability 表 + 状态机（**需先决策**） | P7 + P5 |
| P9 | 稳定化 | no_std/no-alloc 轨道、性能、文档、发布 | 全部 |

关键路径：**P0 → P1 → P2 → P4 → P5**。P3 可与 P4 并行（测试只依赖读侧），P6 可与 P5 并行。

---

## 4. P0 — 地基（已完成）

### 已完成

- [x] workspace 四 crate 骨架，`resolver = "3"`、edition 2024、MSRV 1.87.0
- [x] `[workspace.lints.rust] unsafe_code = "forbid"`
- [x] 核心读路径原型：段表解析、root 解析（含 far / double-far）、标量读、text 读
- [x] 10 个测试（含 `Send + Sync` 编译期断言与 8 线程共享读）
- [x] 首个 commit `1f5011b`
- [x] **CI**（`.github/workflows/ci.yml`）：fmt、clippy `-D warnings`、rustdoc
  `-D warnings`、测试、miri、32 位目标、`no_std+alloc`、纯 `no_alloc`、safety-contract
  模式检查
- [x] **测试脚手架**：`capnp/tests/support.rs`，`read.rs` / `send_sync.rs` /
  `malicious.rs` / `codegen_shape.rs` / `roundtrip.rs` 共用
- [x] **段数上限对齐**：`SEGMENTS_COUNT_LIMIT = 512` + `>=` 判断，边界行为与上游一致
- [x] **段表存储**：`Vec<&[u8]>`（`alloc`）或 `&[&[u8]]`（无堆），由 `cfg` 选择而
  非泛型化——见 §6.3
- [x] **`read_message_from_flat_slice` 的词数上限**：曾是签名收下却丢弃的参数；
  现在经 `Reader::with_word_limit` 真正生效，超限报 `LimitExceeded` 且发生在切分
  段体之前

### 验收标准

`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo +nightly miri test`、rustdoc `-D warnings` 全绿；CI 覆盖上述全部。

## 5. P1 — wire 解码内核（最高风险，最先做）

> **状态（2026-12-02）：核心部分已完成。**

### 5.1 范围

把上游 `private/layout.rs` 的读侧逻辑（约 1,200 行有效逻辑）全部 safe 重写：

| 组件 | 上游位置 | 状态 |
|---|---|---|
| 指针解码（kind / offset / 尺寸字段） | `layout.rs:150-370` | ✅ `wire/pointer.rs` |
| 元素尺寸与位宽 | `layout.rs` `ElementSize` | ✅ `wire/element.rs` |
| far / double-far 跟随 | `layout.rs:500-560` | ✅ `wire/resolve.rs` |
| 边界校验（`interval_in_segment` / `offset_in_segment`） | `private/arena.rs:33-78` | ✅ 并入 `wire/resolve.rs` |
| struct 体解析 | `layout.rs:2466` | ✅ `wire::as_struct` + `message/struct_reader.rs` |
| struct 字段读（标量 u16/u32/u64） | `layout.rs:3416-3480` | ✅ |
| struct 字段读（bool 位域 / mask） | `layout.rs` | ✅ `get_bool_field` / `get_bool_field_mask` |
| union discriminant | `layout.rs` | ✅ `write_union_support` / `set_which` / `which` |
| 遍历预算 | `private/read_limiter.rs` | ✅ `message/struct_reader.rs` 的 `Budget` |

**实现中发现并修正了两个真实 bug**（都是旧 `skeleton.rs` 里的）：

1. **double-far 语义搞反了**。上游 `follow_fars` 显示：double-far 的 landing pad 是
   两字——word 0 是另一个 far 指针 F2（给出**位置**），word 1 是 tag（给出**描述**）。
   旧实现把 tag 当作位置用。`wire/resolve.rs` 的
   `double_far_uses_tag_for_description_not_location` 测试专门守护这个区分。
2. **非 far / 单 far 的 body 位置漏算了 `+1+offset`**。旧实现返回指针自身位置，
   而 body 应开始于指针后一字加有符号偏移。`body_word_index` 集中处理这个运算，
   并在 `i64` 中计算以避免 32 位溢出。

### 5.2 必须明确的设计决策

**D1. 句柄用索引还是 `&[u8]` + 偏移？**

当前原型是 `(msg: &Reader, segment_id, word_index)`。另一种是 `(&'a [u8], word_index)`，少一次 segment 查找但多存一个指针（在 safe 世界里没问题）。

建议：**保持 `&Reader + 索引`**。理由：`no_alloc` 版可以换成单 segment 特化；且 segment 查找是 `Vec::get`，成本可忽略（实测标量读 1.04x）。

**D2. 预算参数怎么传？**

> **状态：已定稿（2026-12-02）。采用 (a) 显式 `&mut Budget` 参数。**

**结论：`Send + Sync` 与「getter 无参数」不可兼得。必须选显式传预算。**

实测过四种形态（见 §5.2.1）：

| 形态 | getter 签名 | `Sync` | 父子句柄共存 | 结论 |
|---|---|---|---|---|
| **(a) 显式 `&mut Budget` 参数** | 带参数 | ✅ | ✅ | **采纳** |
| (b) 句柄存 `&Budget`（`Cell` 内部） | 干净 | ❌ | ✅ | 违背 G4 |
| (3a) 句柄存 `&Cursor`，getter `&self` | 干净 | ✅ | ✅ | 编译不过（`&` 后无法改预算） |
| (3b) 句柄存 `&mut Cursor` | 干净 | ✅ | ❌ | 父子句柄不能共存 |

生成代码的形态已由 `capnp/tests/codegen_shape.rs` 固定下来，它就是 P5 的产出目标：

```rust
// 标量：仅 &self，不扣预算
#[inline] pub fn get_id(self) -> u32 { self.reader.get_u32(0) }

// 指针：显式 &mut Budget
#[inline] pub fn get_name(self, budget: &mut Budget) -> Result<&'a [u8]> {
    self.reader.get_text(0, budget)
}

// has_*：不跟随指针，故不需要预算
#[inline] pub fn has_name(&self) -> bool { self.reader.is_pointer_non_null(0) }
```

`Cursor` 保留为「消息 + 预算」的便捷配对，供驱动遍历的框架代码使用；句柄本身不存 cursor。

#### 5.2.1 为什么「干净签名 + Sync」做不到（实测记录）

**关键前提**：预算必须在读取时被**修改**（扣减）。这是它区别于其他状态的地方。

**形态 (3a)：句柄持 `&Cursor`，getter 取 `&self`**

```rust
impl Handle<'_> {
    pub fn get_nested(&self) -> Result<Handle> {
        self.cx.budget_mut().charge(1)?;   // 编译错误
    }
}
```

```
error[E0596]: cannot borrow `*self.cx` as mutable, as it is behind a `&` reference
```

`&self` 无法获得 `&mut`。**方案 3 的干净签名与「`&Cursor` 而非 `&mut Cursor`」是同一件事的两面，二者只能选一个。**

**形态 (3b)：句柄持 `&mut Cursor`，getter 取 `&mut self`**

```rust
let mut a = Handle { cx, word: 0 };
let b = a.get_nested()?;    // b 借用 a 的 &mut cx
// a 现在被可变借用锁住，与 b 不能同时存活
```

```rust
error[E0597]: `a` does not live long enough
error: lifetime may not live long enough
```

父子句柄不能共存。而 Cap'n Proto 的读模型**天然需要**父子共存（先拿 `root.get_person()`，再让 `person.get_name()`），这会让几乎所有多字段读取都变成复制或重新导航。

**唯一能让（3）生效的方式：把预算换成 `Cell`**

```rust
pub struct CursorCell<'m> { budget: &'m BudgetCell, msg: &'m Reader<'m> }
// budget 内部是 Cell<usize>，于是 &self 就能改
```

代价是实测确认的：

```
error[E0277]: `Cell<usize>` cannot be shared between threads safely
```

即 `CursorCell: !Sync`，进而 `HandleCell: !Sync`。**这正是上游 `Reader` 的处境**，绕了一圈回到起点，违背 G4。

**因此 (3) 只有两条路，且都不可接受**：`&Cursor` 编译不过；`&mut Cursor` 破坏父子共存；用 `Cell` 换来可用性但丢掉 `Sync`。

#### 5.2.2 一个被证伪的乐观说法

本计划初稿曾写「句柄可以放心携带 `&Cursor`，`Send + Sync` 都成立」，并附了通过的断言。**断言本身没错**（`Handle { cursor: &'c Cursor }` 确实 `Send + Sync`），但它**漏掉了最关键的一步**：那样构造的句柄根本无法扣减预算，因而无法实现任何指针跟随。类型层面的 `Send + Sync` 成立，功能层面却不可用。

教训：断言 `Send + Sync` 时必须同时断言**该类型能完成其职责**（这里指「能修改预算」）。已在 `cursor.rs` 中补了一条编译期用例覆盖面更广的说明，并在测试里加了实际扣费断言。

**D3. 枚举/union discriminant 的读取**

上游用单独的 `get_data_field::<u16>`。安全侧无需特殊处理，但要保证 union 的 discriminant 越界时返回 `NotInSchema` 而非 panic。

### 5.3 32 位正确性（必须在这一阶段就解决）

上游踩过的坑，全部要在 safe 版里天然规避：

| 坑 | 上游成因 | safe 版的天然解法 |
|---|---|---|
| 指针偏移 2^29 词 = 2^32 字节 | `isize` 转换溢出 | 全程 `i64` 中间量 + `try_from`，见 `skeleton.rs` 的 `compute_body` |
| InlineComposite 词数上界 2^29 | `usize` 乘法回绕 | `checked_add` / `checked_mul` |
| drv 索引 `usize::MAX` | `usize` 加法回绕 | `checked_add` |

**断言**：`wire/` 模块下**禁止出现裸 `+`/`*`/`as` 类型转换**，全部走 `checked_*` + `try_from`。可用 clippy 强制：
```toml
# capnp/Cargo.toml
[lints.clippy]
arithmetic_side_effects = "deny"   # 阶段内先 warn，稳定后转 deny
```

### 5.4 验收标准

| 判据 | 状态 |
|---|---|
| 移植上游读侧回归测试（见 §7.1 清单） | ✅ 9 个，全部通过 |
| `cargo +nightly miri test` 无 UB | ✅ 42 个测试全绿 |
| `cargo test --target i686-unknown-linux-gnu` 全绿 | ⚠️ **环境受限**：`cargo check` 通过（32 位类型层正确），但 macOS 无 i686-linux 链接器，测试无法**运行**。CI（Linux）上必须执行；本地只能做到编译验证。 |
| clippy 零警告（含 `--all-targets`） | ✅ |

---

## 6. P2 — 列表与文本

> **状态（2026-12-02）：已完成。**

### 6.1 范围

| 类型 | 上游 | 状态 |
|---|---|---|
| 列表解析（原始 / inline composite） | `read_list_pointer` | ✅ `wire/list.rs` |
| `struct_list` | 331 行 | ✅ `wire::as_list` + `StructReader::get_struct_list` / `get_struct_from_list` |
| `text` | 351 行 | ✅ `StructReader::get_text`（经完整解析路径，支持 far） |
| `data` | `data.rs` 95 | ✅ `StructReader::get_data`（零拷贝 `&[u8]`） |
| `primitive_list` | 414 行 | ✅ `wire/primitive_list.rs`，按 D4 分派 |
| `text_list` | 287 行 | ✅ `wire::TextList` |
| `data_list` | 249 行 | ✅ `wire::DataList` |
| `any_pointer_list` | 214 行 | ✅ `wire::AnyPointerList` |
| `list_list` | 322 行 | ✅ `wire::ListList` |
| `enum_list` | 301 行 | ✅ `wire::EnumList` |
| 放大读取防护（void / 零尺寸列表） | `amplified_read` | ✅ `Budget::charge_amplified` |
| 嵌套深度限制 | `nesting_limit` | ✅ `Budget::descend` / `with_nesting` |
| `capability_list` | 303 行 | ✅ `wire::AnyPointerList` 以索引形式承载；`get_capability` / `set_capability` |

**实现中修正的缺陷**：

- `text` / `data` 列表的 **null 元素**原本会走解析路径并报错；现在与单字段读取一致地读为空值（上游 `text_list::get` 对 null 返回空串）。
- `EnumList::get` 的未知枚举值语义：`Err(Some(code))` 对应上游 `NotInSchema`，越界则是 `Err(None)`。注意 `u8: TryFrom<u16>` 只做范围检查，测试必须用真实枚举才能覆盖这条路径。

### 6.2 D4 决策：primitive list 的零拷贝

> **状态：已定稿，采用 (c) 按元素宽度分类。**

| 方案 | `u8`/`i8` | 多字节 | 结论 |
|---|---|---|---|
| (a) 全部逐元素解码 | 也失去 | 失去 | 否 |
| (b) 全部 `&[u8]` | 零拷贝 | 零拷贝但类型不安全 | 否 |
| **(c) 按元素宽度分类** | **零拷贝** | 逐元素解码 | **采纳** |

实现（`wire/primitive_list.rs`）：

```rust
pub struct Reader<'l, 'a, T: Primitive> { list: ListBody, msg: &'l Reader<'a>, .. }

impl<'a> Reader<'_, 'a, u8> {
    pub fn as_bytes(&self) -> Result<&'a [u8]>;        // 零拷贝
}
impl<'l, 'a> Reader<'l, 'a, i8> {
    pub fn as_bytes(&self) -> Result<&'a [u8]>;        // 零拷贝（按字节看）
}
impl<'l, 'a, T: Primitive> Reader<'l, 'a, T> {
    pub fn get(&self, i: usize) -> T;                  // 所有类型
    pub fn try_get(&self, i: usize) -> Option<T>;      // 越界返回 None
    pub fn iter(&self) -> impl Iterator<Item = T> + '_; // 所有类型
}
```

**关键点**：返回的 `&'a [u8]` 借的是 **segment 数据**，不是 `Reader`，所以生命周期等同于消息本身。

`bool` 列表是 bit 打包，逐位读（`check_expected` 对 `Bit` 期望返回 `NotAList`，与上游语义一致）。

**代价确认**：多字节 primitive list 失去 `&[T]` 视图。这是安全的必付成本——`&[u8] -> &[u16]` 需要断言对齐，safe Rust 无法表达。

### 6.3 段表存储（P0 技术债的正式解决）

`Vec<&[u8]>` 在 `no_alloc` 下不可用。设计：

```rust
// 有 alloc：任意段
pub struct Reader<'a> { segments: Vec<&'a [u8]>, .. }

// no_alloc：最多 N 段，N 可配
#[cfg(not(feature = "alloc"))]
pub struct Reader<'a, const N: usize> { segments: [Option<&'a [u8]>; N], .. }
```

或者更彻底：`Reader` 泛型化在 segments 来源上（对齐上游 `Reader<S: ReaderSegments>` 的思路，但用 trait 而非裸指针）。**建议做后者**，与上游 `Reader<S>` 的接口形态一致，便于用户迁移。

### 6.3.1 实测评估：泛型化的成本高于收益（暂缓）

尝试过一次完整的 `Reader<'a, S: Segments<'a>>` 泛型化，做了 `Segments` trait
（`Vec`/`&[u8]`/`SegmentArray<N>` 三种实现）并让 `Reader` 接受任意来源。编译通过的
代价是**38 处签名要跟着改**：

| 文件 | 需改的函数签名 |
|---|---|
| `wire/list_types.rs` | 10 |
| `wire/resolve.rs` | 5 |
| `message/struct_reader.rs` | 5 |
| `message/canonical.rs` | 5 |
| `wire/list.rs` | 4 |
| `wire/struct_list.rs`, `message/cursor.rs` | 各 2 |
| `wire/canonical.rs`, `serialize.rs`, `schema.rs` | 各 1 |

问题不在数量，而在**扩散面**：`StructReader` 持有 `&'m Reader<'a>`，它又被所有列表类型、
反射、canonical 复用，所以 `S` 参数会渗透到每一层的公开签名里。这会让生成的代码
（`struct Reader<'a>`）也多一个类型参数，与「生成代码简洁」的目标冲突。

**决定：已实现，用 `cfg` 别名而非类型参数。** 上述评估的正确结论不是「不做」，而是
「别用泛型」：段表类型由 `cfg` 选择（`alloc` 下是 `Vec<&'a [u8]>`，否则是
`&'a [&'a [u8]]`），`Reader<'a>` 因此保持非泛型，38 处签名一处都不用改。

无堆构建下不可用的模块按 `alloc` 门控：builder / arena / struct_builder / canonical /
copy / word，以及 `Reader::new` 与 `arena_bytes`。调用方改用
`Reader::from_segments(&segments, table_bytes)` 自己切分好的段。

`capnp/tests/no_alloc/` 验证这条路径：`#![no_std]`、依赖 `capnp` 且不开任何 feature，
手写一段消息后读 u32 与 text。它**独立成 workspace**，因为 Cargo 会跨 workspace 合并
feature——放在父 workspace 里，`std` 会从其它成员泄漏进来，无堆路径就永远不会被编译。
CI 用 `--manifest-path` 构建它。

### 6.4 验收标准

- 读侧 API 覆盖 Cap'n Proto 全部元素类型（Void/Bit/Byte/2/4/8/Pointer/InlineComposite）
- 与上游交叉测试：用上游 `capnp::serialize::write_message_to_words` 生成消息，我们读，逐字段比对

---

## 7. P3 — 恶意输入加固

> **状态（2026-12-02）：读侧已完成。**

### 7.1 可移植的上游回归测试

| 测试 | 保护的性质 | 状态 |
|---|---|---|
| `check_offset_overflow` | 32 位下 2^29 词偏移 | ✅ |
| `negative_pointer_offset` | 负偏移不应 panic | ✅ |
| `inline_composite_word_count_overflow` | 2^29 词列表 32 位回绕 | ✅ |
| `inline_composite_tag_oob` | tag 前进一词至段外 | ✅ `inline_composite_target_one_past_end` |
| `double_far_oob` | double-far 目标未校验 | ✅ |
| `far_pointer_oob` | far 位置 0x1FFFFFFF | ✅ |
| `is_canonical_read_head_oob` | canonical 走查的读头越界 | ✅ `canonical_walk_does_not_run_past_segment` |
| `total_size_out_of_bounds` | 结构体目标越界 | ✅ `struct_target_out_of_bounds` |
| `get_data_field_overflow` | 字段索引耗尽 | ✅ 类型层面不可能触发（见下） |
| `buffer_size_too_small` / `zero_size_alloc` | 分配器边界 | ✅ `malicious.rs` 的分配器越界用例 |
| `init_text_overflow` | `u32::MAX` 文本长度 | ✅ `init_text` 走 `checked_add` + `u32::try_from` |
| `primitive_list_as_slice` | `as_slice` 语义矩阵 | ✅ 由 D4 的 `as_bytes` 语义覆盖 |
| `canonicalize` / `text_comparisons` / `message_size_in_words` | 功能性 | ✅ `message/canonical.rs`、`Size in words` = `Builder::size_in_words` / `Reader::total_bytes` |

**`get_data_field_overflow` 为何暂不做**：该测试要求用 `usize::MAX` 作为字段索引调用
`get_data_field`，且必须是 `usize::MAX + 1` 在 release 下回绕才触发。我们的
`data_field<N>` 第一行就是 `checked_mul` / `checked_add`，回绕在类型层面不可能发生
（`usize::MAX` 索引直接走 `checked_add` 返回 `None`，读为默认值 0）。将在 P4 补一个
等价断言以固化这条性质，而不是复刻上游的具体调用形式。

**实现中发现的真实 bug（由 P3 的测试工作暴露）**：

inline-composite tag 的元素数量存放在**低半字的 bits 2..32**，而列表指针的计数在
**高半字的 bits 3..32**。`as_list` 原先把列表指针的字数当成元素数，导致所有 struct
list 的 `element_count` 都是错的（等于字数）。此前的测试没能发现，因为它们要么手工
构造 `ListBody`、要么恰好字数==元素数。

新增的 `element_count_comes_from_tag_not_word_count` 测试专门用「2 个元素 × 每元素 2 字」
（字数 4 ≠ 元素数 2）来区分这两个字段，这类测试才具备鉴别力。

### 7.2 Fuzz

上游有 4 个 fuzzer（`test_all_types`、`canonicalize`、`serialize_packed_read_no_alloc` 等）。新项目在 P2 结束时建立等价的 `cargo-fuzz` 目标，并把语料库从上游继承（`capnp/fuzz/` 下若有 corpora）。

### 7.3 一个必须正面处理的问题：RPC 的无锁诉求

**结论：做不到，必须选边。**

| 选项 | 后果 |
|---|---|
| (a) `Rc<RefCell<_>>` + 单线程 executor（上游选择） | 全 `Send` 失败；库整体 `!Send` |
| (b) `Arc<dyn Capability + Send + Sync>` + 内部同步 | 有锁；违背 G2 |
| (c) 两套后端：数据消息全 safe 无锁；RPC 层单独声明"含同步" | 部分满足；文档要说清楚 |

**建议 (c)**：`capnp` crate 保持 G1–G5 全部成立；`capnp-rpc` 明确声明其同步策略（`Arc` + 一次性初始化锁或 `async` 下的 channel），并在 README 写清"RPC 层不满足无锁，这是语义决定的"。

### 7.4 验收标准

- 20 个移植测试全绿
- fuzz 运行 24 小时无 crash、无 panic
- `cargo +nightly miri test --target i686-unknown-linux-gnu` 全绿

---

## 8. P4 — 写入路径

> **状态（2026-12-02）：基础部分完成（标量、结构体、文本）。**

### 8.1 范围

| 组件 | 上游 | 状态 |
|---|---|---|
| `Allocator` trait（safe 化，D6） | `message.rs:428`（`unsafe trait`） | ✅ `message/word.rs` |
| `Word` / `Segment`（对齐与零初始化保证） | `lib.rs:Word` | ✅ |
| arena（段管理、字节读写） | `private/arena.rs` | ✅ `message/arena.rs` |
| struct builder（标量 / 嵌套 / 文本） | `layout.rs` 写侧 | ✅ `message/struct_builder.rs` |
| 序列化输出（段表 + 体） | `serialize.rs` 写侧 | ✅ `Builder::to_bytes` |
| primitive list builder | — | ✅ `init_list` |
| struct list builder（含 tag 编码） | — | ✅ `init_struct_list` / `get_struct_element` |
| 分配游标（dense placement） | `private/arena.rs` 分配器 | ✅ `Arena::reserve` / `reserve_until` |
| capability | — | ✅ 只读写表索引（`get_capability` / `set_capability`）；解析归 `capnp-rpc` |
| `SingleSegmentAllocator` / `ScratchSpaceAllocator` | 各约 40 行 | ✅ `message/word.rs` |
| canonicalize（写侧规范化） | `set_root_canonical` | ✅ `message/canonical.rs` |
| `ScratchSpaceAllocator` / `SingleSegmentAllocator` | 各约 40 行 | ✅ `message/word.rs` |

**端到端验证**：`tests/roundtrip.rs` 用写侧构造消息、读侧解析回来，12 个测试覆盖
标量、嵌套结构体、文本、struct list、primitive list、空槽位、越界拒绝、段表字节布局比对，
以及 struct list 元素存储的互不干扰。

**实现中修正的两个真实缺陷**：

1. **分配游标缺失**。早期实现用「段长度」当分配起点，导致 body 落在段的**预留容量尾部**，
   既浪费空间又让消息无法成为 canonical。改为显式游标（`Arena::used`）后分配是稠密的。
2. **`init_root_struct` 未推进游标**。游标改造后，root 的 body 没有被计入，后续嵌套对象
   会覆盖 root 的指针字。修法是在初始化 root 时 `reserve_until(root_ptr + body)`。

这两条都是「测试先失败、再修实现」发现的：`roundtrip` 的 4 个用例在游标改造后立刻变红。

**struct list 的 tag 编码**是最容易错的地方（P3 曾在读侧踩过同一坑）：列表指针的高半字存
**字数**（不含 tag），而 tag 的低半字存**元素数**。`struct_list_roundtrip` 现在端到端验证
这条往返。

**canonicalize 的关键实现细节**：canonical 形式禁止两个区段出现尾部零字。仅仅「紧凑放置」
不够——源 struct 可能声明了 3 个指针槽却只用 2 个，或声明 2 个数据字但最后一个是 0。
因此 `trimmed_shape()` 会扫描源 struct，找出**最后一个非零数据字**和**最后一个非空指针槽**，
据此决定目标尺寸。缺了这一步，canonicalize 的输出会被自家的 `is_canonical()` 拒绝
（这个失败在测试里真的发生了）。

### 8.2 D5 决策：builder 架构

> **状态：已定稿，采用选项 C（索引 arena + `RefCell`）。以下 Send/Sync 矩阵为实测。**

| 类型 | `Send` | `Sync` | 原因 |
|---|---|---|---|
| `Arena { RefCell<...> }` | ✅ | ❌ | `RefCell<T>: Send` iff `T: Send`；它永远不是 `Sync` |
| 拥有 arena 的 `Builder` | ✅ | ❌ | 整体移动没问题 |
| 借用 arena 的句柄（`StructBuilder`） | ❌ | ❌ | `&Arena: Send` 要求 `Arena: Sync` |

**结论：写侧的 `Send`/`Sync` 与读侧本质不同。** 写入需要独占访问，句柄必然绑定于
单一所有者。**G4（句柄 `Send + Sync`）只适用于读侧**，计划书 §1.1 的措辞据此限定。

**多句柄共存已验证**（选项 C 的核心诉求）：

```
parent + 2 children 同时存活并各自写入 → (parent=43, a=100, b=200)
```

**借用边界**：写侧不返回 `&mut [u8]`。`RefCell` 的逐次借用意味着「持有切片视图时写同一
arena 会 panic」，因此改成 `write_bytes` / `read_bytes` 这类**传入字节**的接口，借用
不跨越调用边界。这也是零 `unsafe` 的关键：不交出消息内部的裸借用。

### 8.3 D6 决策：Allocator trait

> **状态：已定稿并实现。**

上游 `Allocator` 是 `unsafe trait`，返回 `NonNull<u8>`，附带三条前置条件（零初始化、
有效直到释放、8 字节对齐）。安全版把条件变成类型保证：

```rust
pub trait Allocator {                        // 安全 trait，非 unsafe
    fn allocate_segment(&mut self, min_words: usize) -> Result<Segment>;
}
pub struct Segment { words: Vec<Word> }
```

`Vec<Word>` 天然满足三条：
1. 零初始化 —— `vec![Word::ZERO; n]`
2. 生命期 —— 所有权在 `Segment`
3. 8 字节对齐 —— `#[repr(C, align(8))] struct Word`

**收益**：自定义分配器在类型层面无法违反不变量。测试
`words_in_a_vec_are_contiguous_and_aligned` 固化「相邻字恰好相隔 8 字节」这一 wire
格式前提。

### 8.2 D5 决策：builder 架构

> **状态：已定稿，采用选项 C（索引 arena + `RefCell`）。以下 Send/Sync 矩阵为实测结果。**

**实测矩阵**（`/tmp/d5_probe`，`#![forbid(unsafe_code)]`）：

| 类型 | `Send` | `Sync` | 原因 |
|---|---|---|---|
| `Arena { RefCell<...> }` | ✅ | ❌ | `RefCell<T>: Send` iff `T: Send`；永远 `!Sync` |
| **拥有 arena 的 `Builder`** | ✅ | ❌ | 整体移动没问题 |
| **借用 arena 的句柄**（`StructBuilder` 等） | ❌ | ❌ | `&Arena: Send` 要求 `Arena: Sync`，而它不成立 |

**结论：写侧的 `Send`/`Sync` 与读侧不同。** 这不是缺陷，而是可变消息的本质：
写入需要独占访问，所以句柄必然绑定于单一所有者。上游的 `Builder` 也是这样
（它的 `unsafe impl Sync` 仅对 `BuilderArenaImpl`，而句柄持裸指针同样 `!Send`）。
**G4（句柄 Send + Sync）只适用于读侧句柄**，计划书 §1.1 的措辞需要相应限定。

**多句柄共存已验证可行**（选项 C 的核心诉求）：

```
parent + 2 children 同时存活并各自写入 → coexist: (43, 100, 200)
```

**借用摩擦边界**（唯一需要用户注意的行为）：持有 `RefMut<[u8]>`（如 text 视图）
的同时写入同一 arena 会 panic `already borrowed`。实测确认：

```
write while text guard alive: PANIC（借用冲突）
after drop: OK
```

`RefCell` 的处方式行为与 mp5 相同，可接受：文档要说明「不要跨写操作持有切片视图」。

架构：

```rust
pub struct Builder {                       // 拥有 arena
    arena: Arena,                          // Arena { segments: RefCell<Vec<Segment>> }
}
pub struct StructBuilder<'a> {             // 借用 arena，Copy，纯索引
    arena: &'a Arena,
    segment: u32,
    word: usize,
    data_words: u16,
    pointer_count: u16,
}
```

代价（与初稿一致，已实测确认）：**无法返回 `&'a mut [u8]`**。`text::Builder` 的
可写视图只能给 `RefMut<'_, [u8]>`。上游的 `as_bytes_mut(self) -> &'a mut [u8]`
在安全前提下不可能实现。

### 8.3 D6 决策：Allocator trait

> **状态：已定稿。**

上游 `Allocator` 是 `unsafe trait`，因为返回 `NonNull<u8>` 并要求零初始化、对齐、
生命周期由 arena 管。安全版改为返回**段缓冲**，把「正确初始化」变成类型保证：

```rust
pub trait Allocator {
    /// Returns a zeroed segment of at least `min_words` words.
    fn allocate_segment(&mut self, min_words: usize) -> Result<Segment>;
}
pub struct Segment { words: Vec<Word> }      // 零初始化由 Vec 的构造保证
```

`Vec<Word>` 天然满足三条要求：
1. 零初始化 —— `vec![Word::zero(); n]`
2. 有效直到释放 —— 所有权在 `Segment`，随 arena 存活
3. 8 字节对齐 —— `#[repr(C, align(8))] struct Word`

因此**不需要 `unsafe trait`**，自定义分配器也无法违反不变量。这是 D6 的核心收益。

上游 `Allocator` 是 `unsafe trait`，因为返回 `NonNull<u8>`。safe 版必须改成返回"段句柄"：

```rust
pub trait Allocator {
    /// 返回一个可增长为零初始化字节的段。
    fn allocate_segment(&mut self, min_words: usize) -> Result<SegmentBuf>;
}
pub struct SegmentBuf { words: Vec<Word> }   // 或 into_raw 的 safe 封装
```

自定义分配器（如嵌入式）如有必要，在其内部保留 unsafe，但**库本身不暴露 unsafe trait**。

### 8.4 验收标准

- 写侧 API 覆盖全部元素类型
- 写出 → 上游读，逐字段一致（G7 的另一半）
- 上游 5 个写侧回归测试（`init_text_overflow`、`zero_size_alloc`、`scratch_space_heap_allocator`、`single_segment_allocator`、`buffer_size_too_small`）移植并绿

---

## 9. P5 — 代码生成

> **状态（2026-12-02）：已打通「请求 → 生成 → 编译」全链路，无需 C++ 二进制。**

### 9.1 范围

`capnpc` 需要产出与上游**不同的** Rust 代码（因为 API 形状不同），但必须解析**同一个** `CodeGeneratorRequest`。

| 组件 | 上游 | 新项目 |
|---|---|---|
| 请求解析（`schema.capnp`） | — | ✅ `capnpc/src/schema.rs` |
| 代码生成 | 3,051 行 | ✅ `capnpc/src/codegen.rs`（struct reader 部分） |
| `CompilerCommand`（build.rs 入口） | 391 行 | ✅ `command.rs`，端到端测试 `capnpc/tests/e2e.rs` |
| `codegen.rs` | 3,051 行 | 重写，预计 2,200–2,600 行 |
| `codegen_types.rs` | 445 行 | 重写 |
| `pointer_constants.rs` | 124 行 | 重写 |
| edition 测试矩阵 | 4 个 crate（2015/2018/2021/2024） | 至少 2018/2021/2024 |

### 9.2 生成代码的形态变化

上游生成（标量）：

```rust
pub fn get_qid(self) -> u32 { self.reader.get_data_field::<u32>(0) }
```

新项目（D2 已定稿为 (a)）——**标量 getter 完全不变**：

```rust
pub fn get_qid(self) -> u32 { self.reader.get_u32(0) }
```

**只有指针类 getter 增加预算参数**：

```rust
// 上游
pub fn get_params(self) -> ::capnp::Result<payload::Reader<'a>> { ... }

// 新项目
pub fn get_params(self, budget: &mut Budget) -> Result<payload::Reader<'a>> { ... }
```

`has_*` 方法也不变（不跟随指针，无需预算）。

**这是一次全量 API 变更**，意味着生成代码不能与上游共用（可以借鉴结构，不能复制输出）。但变更范围比初稿预估的小得多：**只有指针 getter 的签名变了，标量与 `has_*` 保持原样**，因此风险 R2 的样板量可控。

产出的权威参照是 `capnp/tests/codegen_shape.rs`——它手写了生成器应产出的代码，P5 完成时应能逐字形对上。

### 9.2.1 关键洞察：请求本身就是消息

`CodeGeneratorRequest` 是普通的 Cap'n Proto 数据，所以可以用**本项目的运行时**解析它。
这让整条链路可以在没有 C++ `capnp` 二进制的情况下端到端测试：测试用**写侧**构造一份请求，
用**读侧**解析，再交给生成器。

`capnpc/tests/codegen.rs` 的五个测试：

| 测试 | 验证 |
|---|---|
| `generates_readers_from_a_self_built_request` | 节点/字段被正确解析，生成代码形态符合 D2 |
| `generated_code_actually_compiles` | **把生成的源码写成独立 crate 并用 cargo 编译** |
| `generated_code_compiles_against_the_runtime` | 结构性质（括号平衡、指针 getter 必须带 budget） |
| `rejects_unsupported_types_rather_than_emitting_broken_code` | 不支持的类型报错而非产出坏代码 |
| `generated_source_is_inspectable` | 输出可人读，getter 在 `impl` 内 |

最后一条 `generated_code_actually_compiles` 是最强的验证：它真的调用 `cargo build`。

### 9.2.2 一个必须分清的概念：字段 ordinal ≠ 段内偏移

`schema.capnp` 里每个字段序号（`@0`、`@13`）只是**声明顺序**；实际读写位置由编译器的
`offset` 决定，是所在 section（data 或 pointer）内的**槽位下标**。

我最初的常量表把二者混用，导致 `fields @13` 被当成指针槽 13，读出了 `OutOfBounds`。
修正后：`Node.fields` 是指针槽 3，`Field.slot.type` 是指针槽 2，`Type.typeId` 是数据槽 1。
这类错误不会给出编译错误，只会给出错误的读取结果或越界报错，所以只能靠端到端测试发现。

### 9.3 实现顺序建议

1. 先用**手写代码**跑通 `schema.capnp` 的读取（这是自举的最小集，`capnpc` 自身依赖它）
2. `capnpc-rust-bootstrap` 等价物：用上游 `capnpc` 生成我们需要的 `schema_capnp.rs`，然后逐步替换
3. 实现 tree-walk 式 codegen
4. 建立 edition 测试矩阵，用真实的 `.capnp` 文件回归

### 9.4 验收标准

- `capnp/schema.capnp` 用自家 `capnpc` 生成的代码能编译、能读回
- 上游 `capnpc/test/` 的 schema 集（含 generics、union、nested struct、interface）全部通过
- 4 个 edition 至少 3 个通过

---

## 10. P6 — 运行时反射

> **状态（2026-12-02）：核心完成。** `capnp/src/schema.rs` + `tests/dynamic.rs`。

范围：上游 `dynamic_struct.rs`(812) / `dynamic_list.rs`(414) / `dynamic_value.rs`(341) / `introspect.rs`(358)。

| 组件 | 状态 |
|---|---|
| 运行时 schema 描述（`StructSchema` / `Field` / `Type`） | ✅ |
| `DynamicStruct`：按名 / 按序号读取 | ✅ |
| union 判别式读取 | ✅ |
| 动态与静态一致性验证 | ✅ |
| 生成的代码产出 schema 描述 | ✅ 每个 struct 发一个 `pub static <NAME>_SCHEMA` + 字段表；group 用 `Type::Group`（共享父级存储，不跟指针） |
| `dynamic_list`（逐元素动态读） | ✅ `ListValue` 持有 body + message，`get(index, budget)` 按 schema 解释元素；struct / primitive / text / data / 嵌套列表 / bool 均覆盖 |
| 泛型 schema 的精确相等 | ⬜ 有意不做，见 §10.1 |

### 10.1 设计取舍：`&'static` 表，不引入注册表

上游用 `TypeId` 实现 `RawBrandedStructSchema` 的精确相等，并依赖一套注册机制。
本项目改为**纯 `&'static StructSchema` 常量表**：

- 无全局状态、无初始化顺序问题；
- 无 `TypeId`，泛型 schema 的相等性在 P6 阶段以「同一个 `&'static` 指针」判定
  （`core::ptr::eq`），语义上比类型擦除更严格；
- 可以同时持有任意多个 schema，不涉及注册表查找。

生成器产出这些表的接线留待下一步；当前 schema 由调用方提供。

### 10.2 一致性验证是核心断言

`tests/dynamic.rs` 的 `dynamic_and_static_reads_agree` 用**同一个消息**分别走静态
getter 与动态 `Value` 路径，逐字段比较 id/count/float/bool/text/data/嵌套 struct。
这是反射可信的前提：动态路径若对 wire 布局有任何不同的理解，这条测试立刻失败。

约束：`DynamicStruct` 需要 `StructReader`，而动态路径没有调用方预算，因此内部使用
无限预算。调用方通过构造 `Reader` 时的选项决定信任程度——这与上游的取舍一致。

---

### 10.3 已修复：group 内嵌套的 union（段错位）

**症状**：`schema.capnp` 里 group 内嵌套的 union 判别值读错（`Type.void` 得到
65528 而非 0），生成代码出现重复判别值、无法编译。

**真实原因与 union 无关。** `list 的元素与持有指针的 struct 并不保证同段`：
far pointer 可以把列表体放到另一个段。而我在性能优化时让
`get_struct_from_list` 复用父句柄缓存的段切片，于是从**错误的段**读元素。

判别值恰好是最先暴露的症状（它依赖具体字节），而普通字段读取得到的值
「看起来合理」，所以只有与已知答案对照才能发现。

**修复**：按 `list.segment_id` 重新取段。代价为零（重新测过性能，无变化）。

**回归测试**：`capnp/tests/lists.rs::struct_list_elements_in_another_segment`
构造父子分处两段的列表。已验证它有鉴别力——把修复回退后该测试失败
（读到 4294967298 而非 111）。

### 10.4 性能基准（`bench/`）

`bench` crate 同时依赖本项目与上游，对**同一份字节做同样的访问**。实测 5 轮：

| 场景 | 本项目 | 上游 | 比值 |
|---|---|---|---|
| u32 + u64 字段读 | ~2.1 ns/次 | ~1.4 ns/次 | **1.6–2.1x** |
| u32 + u64 + text 读 | — | — | **1.10–1.25x** |
| 构建消息（仅本项目） | ~250 ns/次 | 未对比 | — |

解读：

- 标量读每字段慢约 0.7 ns，来自每次访问的**数据区与段边界检查**；上游直接信任裸指针。
  这就是 `unsafe_code = forbid` 的真实价格。
- 含文本读取时差距缩到 ~1.1x，因为我们的文本路径反而更省。
- 绝对值都是纳秒级，只有紧密循环里可测。

测量方法上踩过两个坑（均已修正）：未加 `black_box` 时两侧循环都被常量折叠，得到过
23,000x 的荒谬比值；只 `black_box` 结果而不 `black_box` 句柄时仍有部分提升，得到过
7.98x 的假象。当前 bench 同时 `black_box` 句柄与结果，并做**交叉正确性校验**——两侧
必须读到相同字段值，否则拒绝报告计时。

## 11. P7 — 异步 I/O

> **状态（2026-12-02）：已完成。D7 已定稿。**

范围：`capnp-futures`（上游 1,968 行）。

| 组件 | 上游 | 新项目 |
|---|---|---|
| 流式读（`read_stream`） | 85 行 | ✅ |
| 异步写（`write_queue`） | 348 行 | ✅ 完成，批处理无原子计数 |
| packed 编码 | 817 行 | ✅ `serialize_packed.rs`，双向互通已验证 |
| `serialize::read_message`（流式） | 691 行 | ✅ `capnp-futures::read::read_message_bytes` 分阶段从 `AsyncRead` 读 |

### 11.1 packed 编码（已完成）

`capnp/src/serialize_packed.rs`：tag 驱动的字压缩，解码表用 `const` 构建，零 `unsafe`。

**双向互通已验证**：我们打包的流能被上游 reader 读取（`Ok(MessageSize { word_count: 5 })`），
上游打包的流能被我们解码。

格式细节上踩过一个真坑：**两种 run 的布局不同**。

```
0x00（零运行）   tag, count                      # 没有内联字
0xff（非压缩）   tag, 8 字节内联字, count        # count 是「额外」字数
```

我最初把 `count` 放在内联字之前，导致上游读第一个 payload 字节当作长度，报
`PackedInputDidNotEndCleanlyOnASegmentBoundary`。`capnp/tests/roundtrip.rs` 的两个
`packed_*_layout_is_canonical` 测试把期望字节逐字写出，回归时会立刻可见。

### 11.2 D7 决策：写队列的并发原语

**初稿的说法是错的，已更正。** 原文写「用 `mpsc` 可以在无 atomic 下实现同等语义」——
实测发现 `futures-channel` 的 mpsc **内部就是 `AtomicUsize`**（`mpsc/mod.rs:262,268` 的
`state` / `num_senders`）。换成 mpsc 只是把原子从我们的代码挪进依赖，不是消除。

实测矩阵：

| 方案 | 原子（本项目代码） | 原子（依赖内部） | `Send`/`Sync` |
|---|---|---|---|
| 上游：`Arc<AtomicI32>` + mpsc | 1 处 | mpsc 内部 | ✅ |
| A：`Rc<Cell>` + mpsc | 0 | mpsc 内部 | ❌ `!Send` |
| B：自研单线程队列（`VecDeque` + waker） | 0 | 0 | ❌ `!Send` |
| **C：mpsc + 不额外维护计数** | **0** | mpsc 内部 | ✅ |

**采纳 C**，理由：

1. **不新增原子**。我们的代码零原子，与 A/B 相同；差异只在于依赖内部的实现细节。
   把依赖也算进来批判，等价于要求不用任何标准同步原语，那会让 crate 无法与生态共存。
2. **保留 `Send`/`Sync`**。上游 `Sender` 是 `Send + Sync`，下游（如 `capnp-rpc`）依赖这一点。
   选 A/B 会打破它，收益为零。
3. **批处理不再需要计数**。上游用 `in_flight` 判断「这一批还有没有更多」，其实
   `rx.try_next()` 就能判断：只要能立刻取到下一条，就并入同一批。计数是多余的。

**G3（无 atomic）的准确表述**应改为：**本项目代码不含原子操作**；依赖库内部使用标准
同步原语不算违约，否则等于连 `Arc`/`Mutex` 都不能用。计划书 §1.1 据此限定。

---

### 11.4 codegen 处理 `rpc.capnp`（已完成）

`rpc.capnp`（RPC 协议自身的 schema，26 个节点 / 22 个 struct）用我们的生成器跑通：
**生成的代码零错误、零警告编译**。这是 P8 线上协议的前置条件，也是对 codegen 的
最强检验——它含大量嵌套 union 与 group。

测试 `capnpc/tests/rpc_schema.rs`（fixture 为编译好的请求）覆盖：
节点计数、协议 struct 存在性、`Return` 的 6 个 union 变体、以及生成代码的
`-D warnings` 编译。

**一处测试假设的修正**：我原以为 `Call` 自身有 union，实测上游也报
`discriminantCount = 0`——`sendResultsTo` 是嵌套 group 而非 `Call` 的 union。
协议的主要 union 在 `Return`（6 个变体，判别槽 3）。

## 11.5 D8 决策：RPC 的并发模型与安全边界

> **状态：已定稿（2026-12-02）。**

**决策依据来自项目所有者**：RPC 属于重负载层，使用 `Arc`/锁/原子是合理的；
但**不允许把锁下沉到「读写一个消息字段」这种轻量操作**，也不允许在核心路径出现 `unsafe`。

据此确定的边界：

| crate | 允许 unsafe | 允许锁/原子 | 理由 |
|---|---|---|---|
| `capnp` | ❌ | ❌ | 热路径：读/写一个字段必须无锁、无原子、全 safe |
| `capnpc` | ❌ | ❌ | 构建期工具，无并发需求 |
| `capnp-futures` | ❌ | ❌ | 异步 I/O 本身无共享状态（D7 已论证） |
| `capnp-rpc` | ❌ | **✅** | capability 是共享引用计数句柄，语义上必须同步 |

`unsafe` 由 workspace 的 `unsafe_code = "forbid"` 编译期保证（已验证：临时插入
`unsafe` 立即编译失败）。锁与原子由 CI 的 `safety-contract` job 对 `capnp/src` 做
模式检查——只在核心 crate 检查，`capnp-rpc` 不检查。

**RPC 层的选择：`Arc` + 同步**（非上游的 `Rc<RefCell>`）。这使 `capnp-rpc` 可以
跨线程使用，代价是 capability 路径上有锁——这是本项目接受的取舍，因为锁只出现在
RPC 层，从不进入 `capnp`。

### 11.6 RPC 当前状态（2026-12-02）

协议层已跑通 **bootstrap 的完整往返**，两个 `Connection` 互相驱动、无 I/O：

```
客户端 start_bootstrap() → Bootstrap 帧
服务端 handle()          → 导出 bootstrap cap，回 Return
客户端 handle(Return)    → 记录 return，发 Finish
服务端 handle(Finish)    → 释放 answer 与 export
```

已实现的部分：

| 组件 | 状态 | 说明 |
|---|---|---|
| `tables` | ✅ | question / answer / export 三张表，最低空闲 id 复用 |
| `loop_` | ✅ | 纯函数分派：一帧进，一个 `Inbound` 动作出 |
| `connection` | ✅ | 粘连表与传输；`handle` 是 async，出站帧走 `next_outbound` 通道 |
| `tasks` | ✅ | 每次调用 `tokio::spawn`，`Finish` 用 abort handle 取消 |
| `message::copy` | ✅ | 跨消息对象拷贝（结果值与 `unimplemented` 回显都依赖它） |
| capability 指针 | ✅ | `capnp` 只读写表索引，不认识 capability 本体 |
| 能力表随载荷传递 | ✅ | `Params`/`Results` 都带 `CapTable`；结果里的能力可被导出 |
| 参数里的 capability（回调） | ✅ | `dispatch` 把 payload 的 capTable 解析成本地句柄；`Cap` 实现 `Capability`，回调可被调用；生成器为这类方法生成 `_with_caps` |
| `releaseParamCaps` | ✅ | 调用方说「参数里的能力都释放了」时，按 question 记录的导出逐个减引用（否则每次带回调的调用泄漏一个 export）|
| 远端异常的**种类** | ✅ | `retryable` 决定 `Error::RemoteTransient` / `RemoteRecurring`；`canceled` 是与 `resultsSentElsewhere` 一样的完成态，不再报成「不支持」|
| `sendResultsTo.yourself` / tail call | ✅ | `yourself` 的结果留在 answer 表不外发；`takeFromOtherQuestion` 把它移到转发方的 `Return`，**take 先到也能等**；`resultsSentElsewhere` 是成功而非失败 |
| descriptor 方向 | ✅ | `CapSlot` 区分 `senderHosted`/`receiverHosted`/`receiverAnswer`/`none`，两侧 id 空间不混用 |
| 方法返回 capability | ✅ | 结果根的 capability 被导出，`capTable` 描述它，调用方可继续调用 |
| **与上游 C++ 实现互通** | ✅ | 双向：C++ 客户端调 Rust 服务端、Rust 客户端调 C++ 服务端，均返回 `Hello, Rust!` |
| 传输（无压缩帧） | ✅ | tokio 异步；泛型 `Transport<S: AsyncRead + AsyncWrite>`，`TcpTransport` 是其别名；`select!` 同时推进读帧与出站帧 |
| `capnpc-rust` 插件 | ✅ | `capnp compile -orust:dir` 直接可用，真跑 `capnp` 的回归测试 |
| codegen 的 Builder | ✅ | setter / init / union 选择；客户端可由 schema 驱动构造请求 |
| codegen 的 interface | ✅ | 生成 `Client`（方法构造 Call、`take_*` 解析 Return）与 `Server`/`ServerDispatch`（async trait、按 ordinal + interface id 分派）；参数含 capability 的方法额外生成 `_with_caps` |
| interface 类型字段 | ✅ | 作 capability 表索引读写；`calculator.capnp` 的生成结果 `-D warnings` 编译 |
| `calculator` 端到端 | ✅ | `evaluate` 返回 `Value` cap，pipelined `read` 早于 return 到达，输出 `6.5` |

仍未实现（按阻塞关系排列）：

1. **level-1 的 pipelining 已完整**。空/非空 transform 都能派发；「答案尚未返回就
   到达的调用」被排在该答案的队列里，answer 一产生就按到达顺序派发。协议要求的
   E-order（同一引用上的调用按发起顺序投递）由队列顺序保证。
2. **异步**：`Capability::call` 接收 `Arc<Self>`，返回的 future 是 `'static`，所以
   它能被 `tasks::TaskSet` 持有并被后续 `poll_tasks` 推进。会等待的 capability 不再
   报错：它被挂起，事件源调用 waker 之后，下一次 `poll_tasks` 就产出 reply。生成代码
   的 `Server` 方法也返回 boxed future，因此**服务端可以 await 它刚发出去的回调**——
   这是双向 RPC 完整的前提（同步 `fn` 在回调答案到达前就必须返回）。
3. **tokio 异步传输**：`TcpTransport` 用 `tokio::select!` 同时推进「读下一帧」与
   「写出站帧」。这不是优化而是正确性：服务端 await 回调时，回调的 `Call` 必须在
   它自己的 `Return` 到达之前发出，否则双方各持一帧互等。socket 因此拆成读/写两半，
   一个 `&mut self` 无法同时借出两次。
4. **level 1 内的 `Resolve` 已实现**：`senderPromise` 描述符声明的 promise 收到
   `Resolve` 后，同一个 `Cap` 改为指向对端命名的新目标；解析成异常的 promise 让后续
   调用直接报错而不是照常发帧。`Provide`/`Accept`（level 3）与 `Join`（level 4）仍走
   `unimplemented` 回显；`Disembargo` 的 `senderLoopback` 已应答，`accept` 形式回显。
5. **flow control**：协议的可选优化，不实现也不影响正确性。
6. **非零默认值**：`Default` 覆盖 bool / 全部整型宽度 / float32 / float64 / text / data。
   text 与 data 从 `Value` 的 pointer slot 0 读出，生成时以字节字面量嵌入（含转义）。
   仍不可表达的是 list / struct / enum / interface 的非零默认值（报 `Unsupported`，
   生成器拒绝而不是写零）。
6. ~~`Finish` 的时机~~（已解决）。曾经必须发 `releaseResultCaps = true`，因为写
   `false` 会被对端读成 `true`——`releaseResultCaps` 默认 true，而 Cap'n Proto 用
   `value XOR default` 编码。修了掩码之后 `false` 就是 false，调用方可以保留结果里的
   capability 继续调用（`CA` 侧见 `capnp/tests/bool_defaults.rs`）。

### 11.6.1 union 成员的 setter 不写判别式（已修）

生成器为 union 字段生成的 `set_radius(..)` / `set_employer(..)` **只写值、不写判别式**。
写出的是一个结构合法但含义错的消息：读回时判别式仍是上一次的值，于是 `Employer("Acme")`
读成 `SelfEmployed`。

既有的 union 测试只检查生成代码里**有** `which_raw` 与变体枚举，没有检查 setter 是否
选了成员——「生成的代码形状对」和「生成的代码写入的字节对」是两个不同的断言。

修法：`write_mutators` 接收 `(discriminant_offset, value)`，每个 setter 与 `init` 的表体
开头先写判别式。有一处容易漏、我确实漏了：**有非零默认值的整型/浮点字段**走 `_masked`
分支，最初把选择放进了另一个分支，于是带默认值的 union 字段仍不选成员。选择必须在
分支之前。

回归测试断言「选择出现在写值之前」，并且**验证过它真的会失败**——临时禁用修复后测试立
刻报 `set_radius must select its union member`。一个从不失败的断言没有价值。

找它的方式：写一个 addressbook 示例（struct list + 嵌套 struct + enum + union），跑起来
断言读回等于写入。**生成器的缺陷只在真实使用里出现**，而不在「生成代码能编译」里。

### 11.6.2 形状覆盖测试找出的四处问题（已修）

`capnpc/tests/shapes.rs` 建一个临时 crate，用一个含全部字段形状的 schema（标量、非零
默认值、group、struct list、list-of-list、interface 字段），把每种形状**写入再读回**并
断言相等。它一次找出四处问题——两处生成器缺陷，两处运行时 API 缺口：

| 问题 | 性质 |
|---|---|
| `get_*_list` 生成的返回类型用了 `wire::ListList` 而非 `::capnp::wire::ListList` | 生成器：在外部 crate 里编译不了（`wire` 只在 `capnp-rpc` 内部可见） |
| `typed_list` 既调 `get_list_list` 又调 `ListList::new` | 生成器：前者已返回 typed view，后者要 raw body，类型不符 |
| `List(List(T))` 的 builder 侧拿到 `ListBody` 无法写入元素 | 运行时 API 缺口：新增 `init_pointer_list_element` |
| primitive list 没有写入路径（只有 `get_u8`） | 运行时 API 缺口：新增 `set_primitive_list_element`（按位偏移读-改-写） |

前两处是同一字段形状的两个面（读/编译），后两处是同一种「只有读没有写」的不对称。

**为什么既有测试都没抓到**：calculator 与 hello_world 的 schema 里，list 字段要么是
primitive（走另一条分支），要么根本没有 `List(Text)`/`List(List)`/`List(Struct)` 字段。
**生成器的覆盖缺口和 schema 的形状缺口重合时，两侧的测试都不会报错。**

### 11.6.3 形状覆盖（第二轮）：typed list 与默认值 union 又找出三处

把 schema 扩到 `List(Text)` / `List(Data)` / `List(Enum)` / `List(UInt32)` 与「成员带
非零默认值的 union」之后，又找出三处：

| 问题 | 性质 |
|---|---|
| `element_size_of` 把 `Type::Enum` 归到 `ElementSize::Pointer` | 生成器：`List(Enum)` 的 `init_list` 分配指针大小的元素，2 字节写入 `NotAList`；`EnumList::new` 又拒绝这个形状 |
| 生成的枚举没有 `TryFrom<u16>` | 生成器：`EnumList::get<T>` 要求它，于是**对生成的枚举类型根本不可用**——方法存在、没有类型能满足 |
| `List(Text)` / `List(Data)` 的元素是指针，`init_*` 只给 `ListBody`，无写入入口 | 运行时 API 缺口：新增 `set_pointer_list_text` / `set_pointer_list_data` |

第一处是最隐蔽的：enum 在**字段**里是 u16（`get_u16`），在**列表元素**里也是 u16，但
`element_size_of` 把它和 struct/interface/text/data 一起归为指针。两个位置的宽度不同，
而生成器只在 list 那一侧读错了。

第二处的形状值得记：生成器产出的类型不满足运行时 API 的 trait 约束。这类缺口在「生成
代码能编译」的测试里看不出来——因为那个测试从不调用 `EnumList::get`。

### 11.6.4 形状覆盖（第三轮）：`List(Interface)`

第三轮只补一种形状，因为它是**唯一**一种「元素既不是值、也不是可跟随的位置」的列表：

| 问题 | 性质 |
|---|---|
| `Type::Interface` 在 `write_list_accessor` 落到 `_ => primitives_list` | 生成器：`List(Interface)` 字段的 getter 只返回 raw `ListBody`，调用者拿到一个 body 却没有任何按索引读 capability 的入口 |
| 没有 capability 列表的读取视图 | 运行时 API 缺口：新增 `wire::CapabilityList` |
| 没有 capability 列表的写入入口 | 运行时 API 缺口：新增 `StructBuilder::set_pointer_list_capability` |

`element_size_of` 把 `Type::Interface` 归到 `ElementSize::Pointer` 这次是**对的**——与
11.6.3 的 enum 相反。上游的 `capability_list` 也是用 `Pointer` 元素读，因为 capability
元素就是一个指针 word。同一个 `match` 臂里，enum 错了、interface 对了，区别在**上游
怎么表示它们**：enum 的元素是 u16 编码，interface 的元素是指针索引。

`CapabilityList` 交回的是 `u32` 索引而非可调用对象，与 `get_capability` 的单字段读法
一致：把索引解析成 capability 是 RPC 层的事，`capnp` 不该知道能力传输是什么。这也让
读取路径**不含锁、不含 `Arc`、不含 `unsafe`**，与 D8 一致。null 元素读作索引 `0`
（wire 上「无 capability」的规范编码），`try_get` 报告为 `None` 供需要区分的调用者。

### 11.6.5 形状覆盖（第四轮）：`List(Bool)`

第四轮补的是一种**元素共享存储**的列表——其他每种元素至少占一字节，只有 bit 列表把
八个元素塞进一个字节：

| 问题 | 性质 |
|---|---|
| `Type::Bool` 在 `write_list_accessor` 落到 `_ => primitives_list` | 生成器：getter 只返回 raw `ListBody`，而裸 body **无法寻址**一个 bit 元素 |
| `PrimitiveListReader` 没有 `bool`，`superset_check` 对 `Bit` 一律拒绝 | 运行时 API 缺口：新增 `wire::BoolList` |
| `set_primitive_list_element` 对 1-bit 元素是错的 | 运行时 API 缺口：新增 `StructBuilder::set_bool_list_element` |

第三处值得记：共用 setter 的位运算前提是「元素占整字节」，对 bit 元素它会算出
`u64::MAX >> (64 - 1)` 再移位，**清掉除目标位以外的所有位**——正好与需要的相反。
所以不是参数校验问题，是两种寻址规则，必须分开。

`BoolList` 用 `step_bits` 而非元素下标做位寻址，因为**把 struct 列表读作 bool 是合法的
schema 演进**（struct 的第一个字段是 `Bool`），那时步长是 struct 的位宽。只用下标会读到
错误的位。这条规则由 `bool_list_honours_a_wider_stride` 钉住。

**字节级对齐**：`capnp convert json:binary` 对 `[T,F,T,F,T,T,T,F,T]` 产出 `0x175`。
`foreign_layout.rs` 里两条用例分别钉住解码与编码——一条用 C++ 的原始 32 字节读，一条
断言我们写出的字节里出现同一个 `0x175`。位序或字节边界任一出错，这条就失败；而「自己
写、自己读」的往返测试对这类错误**完全无效**（两边共享同一个错误假设）。

### 11.6.6 形状覆盖（第五轮）：enum 默认值，以及 `List(List(Struct))`

**enum 字段的非零默认值**是这一轮最值钱的一条，它和 11.6.3 的 `List(Enum)` 是同一个
错误的两个层次：

| 问题 | 性质 |
|---|---|
| `read_default` 不认 `Value.enum`（discriminator 15），归为 `Unsupported` | schema 层：默认值根本没读进来 |
| 生成器对 enum 字段的 getter/setter **不做 XOR** | 生成器：写 `first`（code 0）会存 0，读回时按默认值 `second` 报告——**那次写入静默丢失** |

第二处的失效方式与 union 判别式那类不同：它不报错、不越界，只是把写进去的值换成了默认
值。只有「写非默认成员」的测试能抓到——写默认成员、或者干脆不写，都会通过。

顺带修掉一个对称问题：schema 对「没有声明默认值的 enum 字段」报的是 `Enum(0)` 而不是
`Zero`，于是这类字段也曾生成 `set_u16_masked(…, 0u16)`。现在 `int_mask` 在 `raw == 0`
时返回 `None`，两种表示统一走 plain accessor。

**`List(List(Struct))`** 的缺口是「可分配但写不进去」：

| 问题 | 性质 |
|---|---|
| `init_pointer_list_element` 明确拒绝 `InlineComposite` | 运行时 API 缺口：外层列表能分配，内层无法初始化 |
| 该 schema 本身合法（C++ 编译器接受并产出嵌套 composite 列表） | 所以这是缺失而非未实现 |

`InlineComposite` 需要 tag word 描述元素布局，一个 `element_size` 参数表达不了——这是
拒绝它的正当理由。新增的 `init_struct_list_element` 带 data/pointer 两个维度，让外层
指针槽可以填充；它与 `init_struct_list` 写同一套 tag 布局，只是目标是列表元素而非字段。

**字节级对齐**：两个默认值 enum 的 C++ 输出直接证明了 XOR——写 `first`（code 0，默认
`second`=1）存 `0x0001`，写 `second` 存 `0x0000`。嵌套 struct 列表的 72 字节也逐字节
对照过，其中 tag word 的「低半 = 元素数、高半 = 字数」正是往返测试永远抓不到的那种错误
（两边会一致地写反）。

### 11.6.7 形状覆盖（第六轮）：union 的 list 成员不写判别式

11.6.1 修的是「union 成员的普通 setter 不写判别式」。这一轮找到同一个缺陷漏在**列表
初始化器**上：

| 问题 | 性质 |
|---|---|
| `write_list_mutator` 没有接收 `discriminant`，`Type::List` 分支也没传 | 生成器：`init_names(n)` 只分配列表，判别式停在旧成员 |

后果与普通 setter 相同，但更难发现：**列表确实写进了消息**，只是通过 union 不可达。
读回时 `which()` 报的是上一个成员，数据看起来「消失了」，而字节里它还在。这也解释了
为什么 11.6.1 的测试没抓到：它只覆盖了标量、文本和 struct 成员。

修法与 11.6.1 一致——把 `select` 一路传到 `write_list_mutator`，在每个 `init_*` 的第一
条语句前发出。两个分支（struct 元素、primitive/text/嵌套列表）都要发，漏一个就只修了一半。

**字节级对齐**：C++ 对 `{"item": {"counts": [7, 8, 9]}}` 的输出把判别式 `2` 写进 data
word 的低 `u16`，同时把列表指针放进 pointer 段。两者缺一，字段就是不可达的。

### 11.6.8 反向检查：把已修的缺陷逐个还原

六轮形状覆盖修了十来个缺陷，但「修完之后测试通过」并不等于「测试真的能抓到它」。这
一轮把每个修复逐个**还原**，看测试是否失败，以及失败是断言还是编译错误。

| 还原的缺陷 | 结果 | 捕获者 |
|---|---|---|
| enum 默认值 XOR（getter） | 断言 | `a_defaulted_enum_stores_the_xored_code` |
| enum 默认值 XOR（掩码来源） | 断言 | 同上 |
| union list 成员不 select | 断言 | `initializing_a_union_list_member_selects_it` |
| `element_size_of(Enum)` 归 Pointer | 断言 | `typed_lists_round_trip` |
| bool 列表用下标而非 `step_bits` | **起初漏抓** | 强化后才被抓 |
| bool 列表不清位 | 断言 | `a_bit_list_we_write_packs_into_the_reference_word` |
| inline-composite tag 两半对调 | **起初漏抓** | 补字节级测试后才被抓 |
| capability 列表 null 不读 0 | 断言 | `capability_list_reads_table_indices` |

两处「起初漏抓」是这一轮的主要收获：

1. **`bool_list_honours_a_wider_stride` 没有区分力**。它用 `words[1] = 1`，此时「按下标
   寻址」和「按步长寻址」给出相同结果——两个实现都读到 `[true, false]`。改成
   `words[1] = 0b11` 后两者分歧：错误实现给出 `[true, true]`。

   这是**测试自身的设计缺陷**，而不是被测代码的缺陷。它说明「测试通过」可以是虚假的：
   数据恰好落在两种实现重合的区间上。

2. **`init_struct_list` 与 `init_struct_list_element` 各写了一份完全相同的 tag 编码**
   （30 行逐字重复）。第一次变异只打到 `_element`，而字节级测试走的是 `init_struct_list`，
   于是漏抓。这暴露的不只是测试缺口，是**源码层的共享假设**——正是我在测试里一直警惕的
   那种结构。抽成 `write_inline_composite_tag` 后，一个变异同时命中两条路径。

修复后两条路径各自有了字节级测试：`an_inline_composite_tag_encodes_count_low_and_sizes_high`
（字段路径）与 `a_nested_list_tag_encodes_count_low_and_sizes_high`（元素路径）。

**一个「未被抓到」是预期的**：还原「零默认值不生成 mask」的优化，测试仍然全过。这不是
漏抓——`value XOR 0` 是恒等，两者语义等价。变异测试的价值在于区分「测试太弱」与
「代码等价」，这一条属于后者。

**方法结论**：往返测试对「两端可能一致写错」的错误完全无效（位序、tag 两半、宽度归类）。
字节级断言与变异测试各补一半——前者针对已知的编码契约，后者针对「测试能否区分对错」。

### 11.6.9 反向检查（第二轮）：边界检查与恶意输入

第一轮反向检查针对编码正确性。这轮针对**安全性边界**——`malicious.rs` 的 15 个用例
覆盖了越界、far 指针、段表、限额，但把边界检查本身逐个还原后，四条漏抓：

| 还原 | 结果 |
|---|---|
| `word()` 的 `checked_mul` | PANIC（补测试后） |
| `word()` 的 `checked_add` | PANIC（补测试后） |
| `word()` 的 `get(range)` → 切片索引 | PANIC（补测试后） |
| `segment()` 的 `get(id)` → 索引 | PANIC（补测试后） |

**为什么全漏**：`follow()` 用 `ensure_words()` 在**读取之前**就验证了整个范围。所有恶意
测试都经由 `follow()`，所以 `word()` 永远只收到已验证的索引——它的守卫是**第二道防线**，
从未被任何测试执行过。

这不是「守卫多余」，而是「守卫没测」。区别很重要：冗余守卫在某次重构中会被当作死代码
删掉，而一旦删掉，任何绕过 `follow()` 的新调用路径都是直接可触发 panic 的。

修法是给 `word()` / `segment()` **加自己的单元测试**（它们是 `pub(crate)`，外部测试拿不
到）。五个用例覆盖：末尾索引、乘法溢出、加法溢出、缺失段、段表长度。

其中**加法溢出**的边界值得一提：`index = usize::MAX / 8` 时 `index * 8 = MAX - 7`
是合法字节偏移，乘法通过；再加一个 word 就回绕到**很小**的数。没有 `checked_add`，
`get(0..8)` 会成功，`word()` 会对一个接近 `usize::MAX` 的索引返回消息的第一个 word——
**静默错读**而不是报错。我起初用 `MAX / 4` 测并断言「冗余」，算错后才找到这个精确值。

**另一处漏抓**：union 的 `List(Struct)` 成员。`shapes.capnp` 有 `listChild :Child`
（单个 struct），我误以为它覆盖了 struct 列表分支。加 `listChildren @32 :List(Child)`
后，两处 `{select}` 发射各有对应测试——删任一处都会失败。

**D8 复核**：`capnp` 全部 398 个测试通过，`grep` 确认 `capnp/src` 无 `Mutex` /
`RwLock` / `Atomic` / `unsafe`（`unsafe_code = "forbid"` 在 workspace 级）。

### 11.6.10 反向检查（第三轮）：深拷贝与规范化

这轮转向 `copy.rs`（深拷贝）与 `canonical.rs`（规范化）——两者都是纯逻辑、正确性关键，
且 RPC 的 `capTable` 依赖深拷贝跨段复制。六个变异里起初两个漏抓：

| 还原 | 结果 |
|---|---|
| `copy` 的 double-far 描述指针分支 | 起初漏抓，补测试后 CAUGHT |
| `copy` 的 struct body 计费 | 起初漏抓，补测试后 CAUGHT |
| `copy` 忽略 capability | CAUGHT |
| `canonical` 允许尾零 | CAUGHT |
| `canonical` 允许 far 指针 | 起初漏抓，补测试后 CAUGHT |
| `canonical` 允许区间重叠 | CAUGHT |

**第一处值得细说**。深拷贝的 `describing` 有一个分支：

```rust
let describing = if describing.kind() == Kind::Far {
    Pointer::decode(src.word(target.tag_segment_id, target.tag_word_index)?)
} else { describing };
```

它存在的原因是：对 **double far**，`follow` 从 F2 取**位置**、从 landing pad 取**描述
指针**。若从 body 位置读，读到的是 inline-composite 的 tag——它本身是个 struct 指针，
于是整个列表会被当成单个 struct 复制。

但深拷贝**完全没有多段测试**，而单 far 下 `target.tag_*` 恰好等于原始 slot，所以这个
分支从未执行。补了两条测试：单 far 的 struct list（跨段）与 double far 的 struct list。
后者构造时踩了几个坑——`far` 指针的 `upper` 是 **segment id** 而非 offset，`signed_offset`
是 `lower >> 2`（包含 kind 位）。这两个都是先算错、用 `follow` 的返回值校准后才对的。

**第二处**：`budget.charge(data_words + pointer_count)` 在 `copy.rs` 里出现**两次**
（`copy_object_as_root` 与 `copy_pointer`）。测试走后者，第一次变异打在前者。分开变异后
确认各自可被抓到。这已是第三轮遇到「同一段代码多处复制」，说明它是这个代码库的**系统性
问题**，而不是偶发。

**规范化**只有 3 个测试，覆盖文本、尾零、顺序。补了 far 指针禁止与空 struct 自指。

空 struct 自指那条最终**没有写测试**，原因记在代码里：非自指的空 struct 不推进 `next_word`，
`check` 收尾的「遍历必须消费完整段」条件在任何段长下都会拒绝它。所以把规则改成 `Ok(true)`
不产生可观测差异——这是**等价变异**，不是测试缺口。区分这两者是变异测试的核心价值。

### 11.6.11 收敛重复的 wire 编码

三轮反向检查共发现四处「同一段逻辑在两三个入口各写一遍」，每次都导致「修了一处、漏了
另一处」的测试盲区。这一轮把它收敛掉一部分：

| 位置 | 处理 |
|---|---|
| inline-composite tag 编码（2 处） | 上轮已收敛为 `write_inline_composite_tag` |
| `{select}` 发射（2 处） | **保留**：两个分支语义不同（struct 元素 / primitive 元素），必须各发一次 |
| 指针解析（`follow` + far 分支，2 处） | 收敛为 `resolve_described` |
| list 分支 + 计费（2 处） | 收敛为 `emit_described` |
| struct 分支的计费（2 处） | **保留**：根 struct 的尺寸由对象自身决定 |

保留的两处都不是懒惰：`{select}` 的两处对应生成代码里两个真的不同的分支；struct 根的
`init_root_struct(data_words, pointer_count)` 与字段的 `init_struct(slot, ..)` 是两种
不同的分配操作——用闭包参数化能统一，但会引入 `StructBody<'_>` 的生命周期参数并让调用
处变难读，收益不抵成本。这一处改为**加注释说明为何必须分开**，并补一条测试覆盖它的计费，
让「分开」变成有据可查的决定而不是疏漏。

顺带修掉一处真实的冗余：`copy_pointer` 把指针 word 读了**两次**（一次存 `raw`，一次重读
`describing`）。`resolve_described` 接收 `raw` 后第二次读消失。

**验证**：收敛后一处变异即可命中所有调用方（此前需要分开变异两处）。两条计费路径各自的
变异仍分别被测试抓到——`a_bare_struct_charges_exactly_its_own_words`（字段路径）与
`copying_an_object_as_a_root_charges_the_same`（根路径）。

### 11.6.12 反向检查（第四轮）：列表视图与分帧

这轮转向还没被变异测试碰过的纯逻辑模块。按「行数 / 单元测试数」筛，`struct_list.rs`
最可疑：84 行、**零**单元测试，行为只经由生成代码间接验证。

| 还原 | 结果 |
|---|---|
| `struct_list` 接受任意元素尺寸 | 起初漏抓，补测试后 CAUGHT |
| `struct_list` 允许非整字的 data 段 | 起初漏抓，补测试后 CAUGHT |
| `struct_list` 不按元素形状计费 | 起初漏抓，补测试后 CAUGHT |
| `struct_list` 把 data bits 按 32 而非 64 折算 | 起初漏抓，补测试后 CAUGHT |
| `primitive_list` 的 `Bit` 匹配臂 | **不可达**（等价变异） |
| `primitive_list` 的 `Pointer` 匹配臂 | **不可达**（等价变异） |
| `serialize` 的段数上限 | CAUGHT |
| `serialize` 的 `table_tail_words` off-by-one | 起初漏抓，补测试后 CAUGHT |

**`struct_list` 四项全漏**。它被生成的 `child_list::Reader` 包着，任何测试都只是「字段
读回来对不对」，而这四条规则（元素尺寸、整字校验、计费、位宽折算）没有一条会改变那种
往返结果——除非恰好构造出违反它们的消息。补了 5 个直接测试。

**`table_tail_words` 值得单说**：它有三个**跨 crate** 调用者（`capnp-futures` 与
`capnp-rpc` 都靠它读多段帧），但本 crate 的测试自己手算表长而从不调用它。off-by-one
会让所有异步读取多取或少取一个 word。补了直接断言各段数。

**`primitive_list` 的两个臂是死代码，不是漏测**。`Primitive` 的八个实现只映射
`Byte` / `TwoBytes` / `FourBytes` / `EightBytes`，所以 `superset_check` 的 `Bit` 与
`Pointer` 臂永远到不了。同时发现原有一条测试名叫 `bit_list_is_not_primitive_addressable`，
但它实际测的是**宽度比较**而非那个 `Bit` 臂——名字暗示了并不存在的覆盖。改名为
`a_bit_list_does_not_satisfy_a_byte_expectation` 并在注释里写明原因。这两条臂保留，
因为 `Reader::new` 是公开的，加一个 `bool: Primitive` 就会让 `Bit` 臂活起来。

**`segment_count` 的 `wrapping_add` 是等价变异**：`u32::MAX` 用 `wrapping` 回绕成 0
被 `count == 0` 拒绝，用 `saturating` 得 `u32::MAX` 被上限拒绝——两条路都拒绝，
选哪个都不影响可观测行为。

### 11.6.13 反向检查（第五轮）：算术与预算，产出低但确认了一条 32 位限制

上轮判断剩余模块的变异产出会低。这轮验证了，结果符合预期——但也确认了一个本地测不到
的真实限制。

| 还原 | 结果 |
|---|---|
| `round_bits_up_to_words` 用 `/` 而非 `div_ceil` | CAUGHT |
| `charge` 用 `saturating_sub` 而非 `checked_sub` | CAUGHT |
| `descend` 去掉嵌套上限检查 | CAUGHT |
| `ElementSize::Bit` 的位宽 | CAUGHT |
| `ElementSize::Pointer` 的位宽 | CAUGHT |
| `charge_amplified` 的 `usize::try_from` | **64 位等价，32 位不等价** |

**最后一条是这一轮唯一的实质发现**。在 `aarch64` 上 `usize::try_from(u64)` 永不失败，
所以把 `try_from` 换成 `as` 不改变任何可观测行为，变异测试报 MISSED 是正确的。但在
**32 位**上二者截然不同：`as` 会把一个恶意的 2^32 元素 void 列表截断成小数值，几乎
不消耗预算——而这正是 `Budget` 存在的原因（§11.6.9 的放大攻击防护）。

项目同时瞄准两种字宽（§5.3），但本地无法运行 32 位测试：`i686-unknown-linux-gnu` 目标
可以**编译**（`cargo check --target i686-unknown-linux-gnu` 通过），却无法链接——
macOS 上 `ld` 不认 `--as-needed`、`--eh-frame-hdr` 等 GNU 选项。所以 32 位语义只能靠
注释与本轮的记录来保证，不能靠测试。

这一条已写进 `charge_amplified` 的文档注释，说明为何用易错形式而非 `as`，并指出变异
测试报 MISSED 正是这个原因。

**顺带**：`round_bytes_up_to_words` 原本就有边界测试（含 `usize::MAX` 饱和），所以它
的变异不是缺口——它是通过 `round_bits_up_to_words` 实现的，后者已被覆盖。

**结论**：五轮共约 45 个变异，抓出 13 处缺失覆盖与 4 个等价变异。继续对算术层做变异
的边际收益已接近零；若要继续，方向应转向 `capnp-rpc`（连接状态机、表管理），那里还
没做过系统的变异检查。

### 11.6.14 反向检查（第六轮）：RPC 连接的释放与 Finish 纪律

上一轮把 `capnp-rpc` 列为下一个方向。这轮只做了 `connection.rs` 里**释放与收尾**这一组
逻辑（`release_param_exports` / `finish_reply`），四个变异里起初三个漏抓：

| 还原 | 结果 |
|---|---|
| `releaseParamCaps` 被忽略（无条件返回） | 起初漏抓，补测试后 CAUGHT |
| 参数导出从不释放 | CAUGHT |
| `send_finish` 被忽略 | 起初漏抓，补测试后 CAUGHT |
| 异常 return 不释放 | 起初漏抓，补测试后 CAUGHT |

**模式很清楚：只测了「该发生的发生了」，没测「不该发生的不发生」**。

- `releaseParamCaps` 的测试只覆盖 `true` 的那一支，即「释放了」。把整个判断变条件恒真
  （等价于「从不释放」）时，那条测试仍通过——因为它从没构造一个 `false` 的消息。
  为此新增 `encode_return_with_params_retained`，让 `false` 这一侧也能构造出来。
- `send_finish` 同理：没有任何测试断言「`onlyPromisePipeline` 的问题**不产生** Finish 帧」。
  `tables.rs` 有一层测试确认 `send_finish()` 返回 `false`，但那是表项属性，不是
  `finish_reply` 的行为。
- 异常 return 的释放从未被测：只测了 `Return::Results` 路径。

这三个都是**标志位的另一半**。一个布尔标志有两个取值，只测一个会让「取反」或「忽略」
都通过。补的三条测试分别是：
`a_return_without_the_flag_keeps_its_params_exports`、
`a_pipeline_only_question_gets_no_finish`、`an_exception_return_releases_its_params_exports`。

第三条的注释里写了一个值得记住的判断：异常路径是繁忙连接上的**常见**情形，所以它是这类
泄漏里最可能真正发生的那一条。

**顺带修掉一处无效断言**：我最初写的 `assert!(... || true)` 恒真，等于没测。改成解析产出的
帧并断言它是 `Finish` 且题目号正确——测试的是「发了正确的消息」而不是「发了某个消息」。

**一个构造困难值得记**：`exception_return_typed(question_id, reason, recurring)` 的第三个
参数是「这是可恢复错误」，与「异常 return」是两个概念，我最初传了 `1`（当作布尔）导致类型
错误。这类签名需要先读再写。

### 11.6.15 反向检查（第七轮）：表管理与 tail call 的配对

上轮把配对操作列为高发区。这轮验证了这一点，并确认导出表的引用计数本来就测得很好：

| 还原 | 结果 |
|---|---|
| `release` 去掉下溢检查 | CAUGHT |
| `release` 在计数归零时不移除 | CAUGHT |
| `export` 复用 id 时跳过已占用的 id | CAUGHT |
| `note_take` 在结果已到时仍入队 | 起初漏抓，补测试后 CAUGHT |
| `note_take` 从不入队 | CAUGHT |
| `note_take` 返回值取反 | CAUGHT |
| `take_result` 保留副本而非移走 | 起初漏抓，补测试后 CAUGHT |

**导出表的三条全 CAUGHT**，说明引用计数这一块本来就干净——上一轮的「配对操作是高发区」
判断需要修正：**表层的配对**测得不错，漏的是**跨表协作**。

两个漏抓都在 `note_take` / `take_result` 这一组，即 tail call 的「结果还没到」与「结果已到」
两种状态：

- **结果已到仍入队**：`pending_takes` 里留一个永远不会被消费的题目，后续
  `take_pending_takes` 会把同一个题目**再投递一次**。
- **`take_result` 保留副本**：同一份结果会被两次 `takeFromOtherQuestion` 拿到，
  对端会在两个 question id 下看到同一次调用的结果。

两条的共性仍是上一轮的发现：**只测了正常路径**。`note_take` 只有一处调用（`forward_taken`），
而 `forward_taken` 的测试用的是「结果已到」的情形，于是「还没到」那侧的入队逻辑从未被执行；
`take_result` 则只测过「第一次取到」。

补的三条测试把两个状态都覆盖：`note_take_queues_only_before_the_result_lands` 里先构造
未落地的情形（断言入队），再让结果落地（断言不入队）；`take_result_moves_the_result_out`
断言第二次取为空。

**一个构造细节**：`AnswerResult` 没有实现 `PartialEq`，所以断言要写成
`.is_none()` 而不是 `assert_eq!(.., None)`。这类小摩擦每次都要先看类型再写断言。

### 11.6.16 反向检查（第八轮）：pipelining，以及一个让 CI 卡死的挂起

这轮的目标是 pipelining 的「return 前 / return 后」两态。它在变异测试里暴露的却是另一件
更基础的事。

| 还原 | 结果 |
|---|---|
| 已返回的答案仍被 defer | CAUGHT |
| 未知答案被 defer（`unwrap`） | 起初漏抓，补测试后 CAUGHT |
| `drain_deferred` 不 open answer slot | **整套测试挂起**，改测试基建后 CAUGHT |

**最重要的发现不是缺测试，是测试基建的缺陷。**

### 挂起：`next_outbound().await` 没有截止时间

把 `drain_deferred` 里的 `loop_::open_answer(...)` 删掉后，整套 125 个测试**永久挂起**。
原因链条：不 open slot → `dispatch` 后 `send_return_with` 报「答案已结束」→ 任务不产出帧
→ `next_outbound().await` 永远等不到 → 测试卡在那里。

`capnp-rpc` 里 40 个 async 测试，**只有 2 处用了 `tokio::time::timeout`**。也就是说任何一个
让「帧不再产生」的回归，都会以「CI 六小时后超时、报不出测试名」的方式出现，而不是一条
失败的断言。

修法两步：

1. 加 `next_outbound_within(conn, what)`，5 秒截止，超时消息带上下文。
2. **把那 11 处测试从 `flavor = "current_thread"` 改为 `multi_thread`**。这一步是关键：
   在单线程 runtime 上，测试 future 被 await 阻塞时 timer 不会推进，`timeout` 本身也永远
   不触发——我第一版只加了 timeout，第二次验证仍然挂起。

改完后同一个变异产生 7 条清晰的失败，每条都写出「等的是什么帧」：

```
no frame: the parked call replied once woken
no frame: the call was answered
...
```

这比「等六小时」和「报不出名字」都有用得多。

### 另一个缺口：未知答案的 pipelined call

对端可能指向本侧从未打开的 question id（level-0 转发、或陈旧引用）。当前实现返回
`Ok(false)` 交给普通路径；变异成 `unwrap()` 则**在来自网络的输入上 panic**——这是最不该
panic 的位置。没有测试覆盖它，新增 `a_pipelined_call_to_an_unknown_answer_is_not_deferred`。

### 11.6.17 反向检查（第九轮）：把挂起风险扫干净

上一轮发现「测试基建无法可靠报告失败」。这轮把同一个审计推广到其余异步测试。

**量化结果**（`async_tests` / `timeouts`）：

| 文件 | async 测试 | 原先有 deadline |
|---|---|---|
| `capnp-rpc/src/connection.rs` | 40 | 2 |
| `capnp-rpc/src/tcp.rs`（两个模块） | 12 | 6 |
| `capnp-futures`（三个模块） | 0（用同步执行器） | — |

`tcp.rs` 的 11 处 `read_frame().await` 现在走 `read_frame_within`。与上一轮的
`next_outbound_within` 有一处不同：**helper 必须把 `Err` 原样送出去**，因为
`a_truncated_frame_is_an_error` 断言的就是一个协议错误。把 `Err` 也当失败会让那条测试
变成「helper 挂了」而不是「协议错误被正确报告」——我第一次就写错了，测试立刻指出。

**`capnp-futures` 是另一种形状，更危险**：它的测试用**同步忙循环**驱动 future。

```rust
loop {
    match fut.poll(&mut cx) {
        Poll::Ready(v) => return v,
        Poll::Pending => {}
    }
}
```

这些 future 都基于内存游标、立即就绪，所以今天的测试能过。但只要一个变异让它返回
`Pending`，这个循环**永远不停**——不等待任何东西，占满一个核，CI 的超时也照样触发但
没有任何输出。比上一轮的 `.await` 挂起更糟：后者至少阻塞在可中断的等待上。

三处各有一份这个循环（`read.rs`、`write_queue.rs`、`serialize_packed.rs`），已收敛为
`lib.rs` 里 `cfg(test)` 的 `test_executor::block_on`，**带 1000 次 poll 上限**。超限即
panic 并说明「它是在打转，不是在等待」。

新增 `the_executor_refuses_to_spin_forever`（用一个永不就绪的 future）。变异验证：把
有界循环改回无界，这条测试**在 30 秒超时内没有返回**——正是它要防的情形。

顺带发现 `serialize_packed.rs` 里那句「`Waker::noop` 在 MSRV 上不可用」已经过时：workspace
MSRV 是 1.87，而 `Waker::noop` 在 1.85 稳定。`cargo +1.87 check` 通过，注释与那份额外的
`NoopWake` 一并删除。

### 11.6.18 反向检查（第十轮）：异步测试审计收尾

上两轮修的是「测试无法可靠报告失败」。这轮把审计推广到集成测试，收尾。

| 位置 | 状态 |
|---|---|
| `connection.rs` 40 个 async 测试 | 11 处 `next_outbound` 已有 deadline（§11.6.16） |
| `tcp.rs` 12 个 async 测试 | 11 处 `read_frame` 已有 deadline（§11.6.17） |
| `capnp-futures` 三个模块 | 有界执行器（§11.6.17） |
| `bidirectional.rs` 2 个测试 | 本来就是 `multi_thread` + timeout，只有一处裸 `read_frame` |
| `callbacks.rs` 6 个测试 | **裸 `#[tokio::test]` 且 `next_outbound` 无 deadline** |

只有两处需要改：

1. `callbacks.rs::a_capability_call_queues_its_frame` 是**唯一一个**仍在默认
   `current_thread` runtime 上裸等帧的测试。改为 `multi_thread, worker_threads = 2` 并加
   5 秒 deadline。变异验证：注释掉 `queue_outbound` 后，这条测试 5 秒后报
   「the call frame reached the queue within the timeout」而不是挂起。
2. `bidirectional.rs` 的 bootstrap 读取是同一个文件里唯一没被 deadline 包的等待——其余等
   待都有。属不对称而非风险，一并补齐。

**examples 有意不改**：`calculator_end_to_end.rs` 与 `hello_world_client.rs` 里的裸
`read_frame` 是演示程序，阻塞到对端回复正是它们的正常行为。给它们加 deadline 会把「服务
端没起」变成「超时 panic」，用户的诊断体验变差。

**审计结论**：异步测试的每一处「等外来事件」现在都有截止时间，且都在能推进 timer 的
runtime 上。剩下的是 `capnp-futures` 的同步执行器，已有 poll 上限。

### 11.6.19 换维度：`capnp-futures` 没有 example

十轮变异测试后，这轮换方向，检查「用户会怎么用」。结果是 `capnp-futures` **没有任何
example**——它有 `read_message_bytes`、`read_message_bytes_future`、
`OwnedMessage`、`PackedRead`/`PackedWrite`，每个都有单测，但没有任何一处演示它们分别
用在哪一层。

这正是新用户最需要知道的事：`capnp` 有**三个**读取入口，选错不报错，只是行为不符预期。

| 层 | 入口 | 何时用 |
|---|---|---|
| 平坦切片 | `capnp::message::Reader::new` | 字节已在内存 |
| 异步分帧 | `capnp_futures::read::read_message_bytes` | 消息可能分多次到达 |
| 异步打包 | `PackedRead` / `PackedWrite` | 传输层发的是 packed 字节 |

新增 `capnp-futures/examples/serialize/`（独立 workspace，与 `addressbook` 同策略：
`build.rs` 要跑 `capnp` 编译器，不能让主 workspace 依赖它）。示例做三件事：

1. 用生成代码写一个 `Record`，再用生成代码读回，逐字段断言。
2. 同一份字节走**异步分帧层**再读回，断言两次读到的内容相同——这证明两条路径对同一
   消息的理解一致，而不只是各自自洽。
3. **与 C++ 逐字节对照**：`capnp convert json:binary` 对同一记录产出 56 字节，示例里
   内嵌这份段并断言我们写出的字节与之一致，再用它读回。

第三点是最强的证明。前两条只能证明「写侧与读侧互相同意」；若两者都把某字段放在错误的
偏移，所有断言照旧通过，而任何对端都会不同意。有了参考段才排除了这种可能。

**又一次手抄字节出错**：`capnp convert` 的根指针 word 是 `0x00010002`（data words 在低
16 位），我抄成了 `0x00020001`。这次是 example 里的断言直接指出了差异（左右各 56 字节
逐字打印），比我之前几次“读回来的值不对”的诊断成本低得多——因为断言比的是原始字节。

### 11.6.20 文档：从「只有契约」到「有可执行入口」

上轮补了 `capnp-futures` 的 example，这轮检查的是**文档里的代码示例**。发现：

| crate | 文档中的可执行示例（前） |
|---|---|
| `capnp` | 0 |
| `capnp-rpc` | 0 |
| `capnp-futures` | 0 |
| `capnpc` | 1 个 `ignore`（等于没有） |

403 个测试全在 `#[cfg(test)]` 与集成测试里，**crate 级文档一行可执行的代码都没有**。这是
新用户第一眼会看的地方，而它只讲了设计契约（`forbid(unsafe_code)`、无锁、无原子）。

四个 crate 各补了一个：

1. **`capnp`**：写一个 struct、读回来。同时用一张表说明三个读取层的选择（内存
   / 异步分帧 / packed），并明说「选错不会报错，只是行为不符预期」——这是我在
   `serialize` example 里才发现的知识，应该在第一屏就有。
2. **`capnp-rpc`**：一个最小 `Capability` 实现 + `start_bootstrap`。说明「框架、表、
   pipelining、Finish 纪律都是库的事」。
3. **`capnp-futures`**：`read_message_bytes` 配一个无 runtime 的执行器，并说明
   `PackedRead` 只是包在 source 外面、上层调用不变。
4. **`capnpc`**：原有的 `` ```ignore `` 改为 `` ```no_run ``。`ignore` 连**编译**都不做，
   所以 `Request::read` 的签名漂移不会被发现；`no_run` 会编译。验证：把 `read` 改名为
   `read_v2`，doctest 立即报 `E0599`。

**两个 doctest 当场抓到我的错误**，都是只写文档不会暴露的：

- `capnp-rpc` 的示例里我写了 `Error::Failed("refused")`——**这个变体不存在**。编译失败，
  改为实有的 `RemoteRecurring`。
- 同一示例里断言 `start_bootstrap()` 返回的 question id 是 `1`，实际是 **`0`**。运行期断言
  失败，`left: 0, right: 1`。fresh connection 从 0 开始编号。

第二个错误尤其典型：如果只把「question id 从 1 开始」写进文档而不跑，它会一直错下去，
并且会误导任何按它写代码的人。doctest 把「文档正确性」和「代码正确性」绑在了一起。

**顺带修掉自己的一处不一致**：`capnp-futures` 的文档示例里我第一版写了无界的
`loop { poll }`，正是上一轮刚批评过的模式。改为有界 1000 次并附注释。

### 11.6.21 运行时 API 与生成器的错位

审计「公开函数没有调用方」时发现一条具体的：运行时有 `get_u8_masked` /
`get_u16_masked` / `get_u32_masked` / `get_u64_masked` 与对应的 `set_*`，但**生成器一个
都不用**——整数字段的掩码读写是生成器自己拼的 `^ mask` 与 `set_*_masked`，只有 float
走了运行时访问器。

原因是有符号字段：`get_u16_masked` 返回 `u16`，而字段可能是 `i16`，所以生成器要自己
做 `as` 转换。但这个理由只对有符号成立，无符号那支完全可以直接用运行时的：

```rust
// 之前
self.reader.get_u16(1) ^ 1000u16
// 之后
self.reader.get_u16_masked(1, 1000u16)
```

两处都改成了运行时访问器（有符号那支变成 `get_u64_masked(..) as i64`）。好处是掩码
语义只在一个地方实现：运行时是 `value ^ mask`，生成器不再重复拼这个表达式。之前
「运行时有 `_masked` 却没人用」本身就是这个重复的信号。

### 11.6.22 一次没有完成的补测，以及为什么撤掉

这轮还想给 `struct_reader::get_capability` / `get_capability_list` 补直接单测（它们
只被生成代码调用）。写了 6 条，其中 4 条失败，全部**因为我的手算布局错了**：

- `message(pointers)` helper 把 slot 0 的 word 算成 `2`，实际应是 `1`（body 起点）；
- `cap(i)` 一度写成 `ptr(2, i)`，而 `Pointer::Kind::Other` 是 **3**，于是 capability 被
  当成 far 指针读；
- 列表指针的 body 偏移反复算错。

我在一个临时 example 里逐项探查，花的时间超过了测试本身的价值。**决定撤掉**，理由是：
`get_capability` 的单字段行为已有 `shapes.rs` 的 `an_interface_field_round_trips_its_index`
端到端覆盖，`CapabilityList` 在 `list_types.rs` 有 6 条直接单测（含 null、越界、非
capability 元素）。再补一份手写布局的测试，如果布局算错，测的是布局而不是访问器——
这正是我刚刚踩的坑。

记录在这里而不是默默删掉，是因为「哪些地方**有**覆盖」和「哪些地方我尝试过但判断不值得」
是两件不同的事，后者不该看起来像遗漏。

**教训**：Cap'n Proto 的手写布局有三个容易错的常量（body 从「指针后一个 word」起、
`Other = 3`、list 的 `size | count << 3`），每一条我都错过至少一次。需要手写布局时，
先用一个临时 example 打印解码结果，再写测试——或者干脆从已验证的布局复制。

### 11.6.23 把 `Connection::handle` 改回同步

`handle` 的签名是 `async`，但函数体没有一个 `.await`，代码里还挂着一条
`#[allow(clippy::unused_async, ...)]`，理由写的是「async 是契约：调用方用 `.await`
驱动，函数体以后可以随时长出 await」。

那个理由不成立：前半句是循环论证（调用方 `.await` 是因为签名是 async），后半句是
「以后可能变」——这恰好是变异测试十轮里从未兑现的那种预期。

具体判断：

- `handle` 在 `tcp.rs` 的 `select!` **分支体内部**被调用，是顺序执行；即使它是
  async，future 也在第一次 poll 就 Ready，`select!` 得不到任何挂起点。
- 它返回「这一帧**同步产生的**回复」，其余（`Call` 派生的任务）走 `next_outbound`。
  同步语义本来就是它的实际行为。

改为 `pub fn handle(...)` 后：删除那条 `allow`、删除 71 处 `.await`（连接内部 64 处、
tcp 4 处、bench 4 处、examples 5 处），并重写文档说明返回值只含「该帧同步产生的部分」，
以及为什么不是 async。测试 423 个全过，examples 与 bench 都仍正常。

**顺带**：`handle` 原来的文档说「returning the frames to send in reply」，读起来像全部
回复；实际只包含同步部分。这次一并改准确了。

### 11.6.24 把 `unused_async` 提到 `deny` 并全区扫描

`Connection::handle` 那个 `#[allow(clippy::unused_async)]` 之所以能存在，是因为 lint
只在 `warn` 级别——压一下就没了，而压制的理由可以写得听起来很合理（「async 是契约」）。
把它提到 workspace 级 `deny`，理由写在 `Cargo.toml` 里：

> 一个没有 `.await` 的 `async fn` 会误导：读签名的调用方会以为存在挂起点，而 `select!`
> 的某个分支从「立即 Ready 的 future」得不到任何东西。留在 warn 意味着用
> `#[allow(...)]` 加一个像样的理由就能绕过——`Connection::handle` 正是这么活下来的。

**验证 lint 真的生效**：临时加一个 `pub async fn no_await_here()`，`cargo clippy` 返回
101（deny 触发）。不是空设置。

### 全区扫描结果

`unused_async` 只能抓「函数体无 await」。它抓不到的是「有 await，但那个 await 立即
Ready」。这一类要人工判，逐个看库内 async 方法：

| 方法 | 结论 |
|---|---|
| `Registry::call` / `Client::call` | `.await` 的是 `Capability::call` 的 future，等对端回复——真挂起点 |
| `Cap::call_with_params` | 转发给 `call_blocking`，其末尾 `WaitForReply::await` 是真挂起点 |
| `tcp::{read_frame, write_frame, fill, run, write_to, listen}` | 全是 I/O |
| `capnp_futures::read_message_bytes` / `read_word` | `read_exact`，I/O |
| `serialize_packed::read_message_bytes` | 同上 |
| `Capability::call`（trait 方法） | 手工 `Pin<Box<dyn Future>>`，不是 `async fn`——trait 对象要求，且它确实是异步契约 |

**结论：`handle` 是全项目唯一一个「async 但没有挂起点」的库函数**，已在上一次提交里改
成同步。其余都是有真实挂起条件的。

**扫描还确认**：全仓库再没有 `#[allow(unused_async)]` 或
`#[allow(unused_async_trait_impl)]` 残留。

### 11.6.25 `TaskTable::spawn` 曾同时持有两把锁

我之前的回答是「`handle` 不会因为同步锁长时间阻塞线程」，检查时却发现
`TaskTable::spawn` 里两把锁是**嵌套持有**的：

```rust
let mut running = self.running.lock()?;     // guard 活到函数结束
running.insert(question, handle.abort_handle());
let mut started = self.started.lock()?;     // 同一作用域内，第二把
```

`MutexGuard` 没有 `#[may_dangle]`，所以 NLL 不会把 `running` 的 drop 提前到
`insert` 之后——两把锁确实同时被持有。

目前**不会死锁**，因为 `started` 只在这两处使用，没有反向加锁的地方。但这靠的是
「恰好只有一个其它调用点」这个偶然事实，而不是结构保证：下一个给 `started` 加锁并
同时去拿 `running` 的代码就会死锁。

修法：`started` 改成 `AtomicU64`。

- 它是纯单调计数器，没有「需与其他状态一起读」的不变量，锁不提供任何保证；
- `spawn` 里显式加一对花括号让 `running` 的 guard 结束，同时不再有第二把锁；
- `started()` 从 `Result`-ish 的 `map_or(0, ...)` 变成直接 `load`，不再把 poison
  伪装成「0 个任务」。

顺带补了 `the_started_count_is_monotonic`——之前 `started()` 完全没有测试覆盖，一个
「清零」或「只统计存活」的实现都会通过。

**关于「同步锁会不会阻塞 tokio 线程」的完整回答**（这一轮才查清）：

- 有竞争时 `std::sync::Mutex::lock()` 会 park 线程，这是真阻塞，理论上违反 tokio 约定；
- 但本项目的 36 处加锁，临界区全是 `BTreeMap`/`Vec` 的一次操作，几十到几百纳秒，
  **没有任何一处在持锁期间 `.await`、做 I/O 或长循环**；
- 竞争者都是同进程内的短临界区，所以 park 的上限是「另一个线程那几十纳秒」；
- 真正长时间占用 tokio 线程的是 `handle` 里的帧拷贝（128 MB → 24 ms），已在上一轮记录。

### 11.6.26 `WORD_LIMIT` 对齐到遍历限制（128 MiB → 64 MiB）

`capnp-rpc/src/tcp.rs` 的 `WORD_LIMIT` 原是 `16 * 1024 * 1024` words（128 MiB），
文档理由只有一句「对 call/return 协议很宽裕」——**没有依据**。查证后的结论：

**C++ 的实现明确反对这种宽容。** `c++/src/capnp/serialize.c++` 在读取流式消息时：

```cpp
KJ_REQUIRE(totalWords <= options.traversalLimitInWords, "Message is too large.");
```

注释原文：

> **"Don't accept a message which the receiver couldn't possibly traverse without
> hitting the traversal limit."**

`serialize-async.c++` 也有对应的一条（`incoming RPC message exceeds size limit`）。
`serialize.h` 本身没有任何消息大小常量——大小完全由 `ReaderOptions` 决定，默认
`traversalLimitInWords = 8 * 1024 * 1024` words = 64 MiB，与我们的
`DEFAULT_TRAVERSAL_LIMIT_WORDS` 一致。RPC 层不自设上限，`rpc.c++` 里没有构造自定义
`ReaderOptions`。

于是我们内部原本是矛盾的：

| 常量 | 值 | 依据 |
|---|---|---|
| `capnp::message::DEFAULT_TRAVERSAL_LIMIT_WORDS` | 8M words = 64 MiB | 「matching upstream's `ReaderOptions::new()`」 |
| `capnp_rpc::tcp::WORD_LIMIT` | 16M words = 128 MiB | 「很宽裕」（无依据） |

而 `loop_::receive` 正是用 `Budget::default_limits()`（8M words）解析入站帧。也就是说
128 MiB 的传输上限**从来没有实际收益**：8M–16M words 的帧会被读进内存、被 `handle`
的 `bytes.to_vec()` 拷贝（128 MiB 约 24 ms），然后在解析阶段被预算拒绝。

改为 `WORD_LIMIT = capnp::message::DEFAULT_TRAVERSAL_LIMIT_WORDS`，并把 C++ 的那句
原则写进文档。顺带把最坏情况的拷贝从 24 ms 降到约 1.5 ms。

**新增三条测试**，其中一条是这次的关键：

- `the_word_limit_is_the_traversal_limit`——断言两者相等。边界测试用的是**符号**
  `WORD_LIMIT`，所以把常量改大后它们照样通过（验证过：改回 128 MiB 时 MISSED）。
  真正能抓到「传输层比解析器更宽容」的是这条等式。
- `a_frame_over_the_word_limit_is_refused_at_the_header`——声明一个大到越界的段，
  只写表头，断言拒绝。段字数是 `u32`，一个表项让对端用四字节声明 32 GiB 的 body。
- `the_word_limit_itself_passes_the_length_check`——确认不是 off-by-one。

### 11.6.27 反射：修三个静默错读

反射（按 schema 动态读写消息）之前就有代码，但它和生成代码的一致性没被验证过，
三个缺陷都是「读出一个看似合理的值」这一类——没有错误、没有 panic，只是不对。

| 缺陷 | 后果 |
|---|---|
| `get_field` 用 `get_u16(offset)` 而非 `get_u16_masked(offset, mask)` | `u16Default @4 = 1000` 动态读返回 **0**，生成代码返回 **1000** |
| `Field` 没有 `default` | 上一条的根因：schema 表里根本没有默认值 |
| `get_field` 不检查 union 判别式 | 读非活跃成员返回**活跃成员的值**，调用方无从分辨 |

第一条是 `dynamic.rs` 自己的文档所声称要保证的性质（「dynamic 与 static 必须一致」），
但那个测试用的 schema 默认值全是零，所以从未暴露。

**修法与验证**：

1. `capnp::schema::FieldDefault { Zero, Bits(u64) }`，生成器发射。验证覆盖五种形态：
   整数、负数位模式、float 位模式、bool、enum ordinal；text/data 报 `Zero`（表存不下对象）。
2. 每条宽度走 `_masked`，`Zero` 的掩码是 0 而 XOR 0 是恒等，所以一个有符号和一个无符号
   字段共用同一个访问器。
3. `get_field` 检查 `field.discriminant` 与 `which()`，不一致报 `BuildFailed`。

**两条测试先失败后通过**，其中第二条是关键：「写入默认值本身 → 读回写入的值」——
只有这条能区分「应用了掩码」和「只是返回默认值」。

**一个过程教训**：union 的测试我先手写了一份 schema 表，**连续失败四次**，每次都是同一个
原因——我数错了 wire 布局（u32 成员与 u16 判别式槽 1 在同一 word 内重叠，我每次「避免」
重叠的调整只是把错误挪到别处）。最后改用生成器产出的 `shapes` schema，偏移由编译器算。
**手写 schema 表来测动态读取，测的是我的算术，不是访问器。**

### 11.6.29 指针默认值，让 dynamic 与 static 在每一类字段上一致

上一轮结束时，动态读取与生成代码还有一处差异：`textDefault = "unset"`，动态读报告
空字符串。原因是 schema 表是 `'static` 数据，装不下一条消息，而指针默认值是一个对象。

修法是把**字面量**嵌进表，而不是把消息嵌进表：

```rust
pub enum FieldDefault {
    Zero,
    Bits(u64),
    /// A text or data default, as the bytes the schema declared.
    Bytes(&'static [u8]),
}
```

生成器用既有的 `byte_string_literal` 发射它（含引号、反斜杠、非 UTF-8 字节的转义），
动态读取在「指针为空」时返回它 —— 与生成访问器的 `if !is_pointer_non_null { return
b"unset" }` 是同一条规则。

至此 **dynamic 与 static 在每一类字段上都一致**：标量（含负数与 float 的位模式）、
enum 的 ordinal、bool、以及 text/data 的指针默认值。

`dataDefault = "\x01\x02"` 也验证了：`FieldDefault::Bytes(&[1, 2])`。

### 11.6.30 反射在 `no_std` 下曾无法编译

上一轮我提出一个疑点：反射的 `Debug` 用了 `String::from_utf8_lossy`，在 `no_alloc`
下可能不可用。查证后发现比这更基本——**整个 `schema` 模块在 `no_std` 下编译失败**：

```rust
impl std::fmt::Debug for DynamicStruct<'_>   // `std` 在 no_std crate 里不存在
```

而 `nostd` 测试 crate 从未碰过 `schema`（它只测消息与 packed 往返），所以这个问题从
反射加入以来一直没暴露。

**修法**：

1. `std::fmt` → `core::fmt`（`core` 在两种模式下都存在，`std::fmt` 只是它的 re-export）。
2. 反射的可读 `Debug` 需要堆（文本要经过 lossy UTF-8 转成 `String`），所以那部分门控在
   `feature = "alloc"`；无 `alloc` 时给出极简实现（`List[n]` 与 schema 名），而不是让类型
   失去 `Debug`——`Value` 派生 `Debug` 需要它们。
3. `Text` 分支的 `String` 改用完整路径 `alloc::string::String`，避免模块级导入在无 `alloc`
   时解析失败。

**新增测试**：`nostd` crate 加了 `dynamic_read_works_without_std`，它读一个带默认值
（`Bits(1000)`）的字段，所以同时验证「无 std 下反射可用」与「掩码在无 std 下正确」。

三种 feature 组合都验证：`default`、`--no-default-features`、`--no-default-features
--features alloc`。

**一个过程记录**：我写 `#[cfg]` 时把 `feature = "alloc"` 加到了一个 `not(feature = "alloc")`
的注释块前，两个条件互斥，整个 impl 被静默排除。编译错误指向的是 `Value` 的 derive
（`ListValue` 没有 `Debug`），离真正的位置有 50 行。**互斥的 cfg 不会报错，只会让代码消失。**

### 11.6.31 删掉一个不验证任何东西的 feature

`capnp/Cargo.toml` 里有一个空的 feature：

```toml
# Reading a shared message from several threads without atomics or locks.
# This is the default here; the feature exists only so downstream code can
# turn it off to prove it is not silently relying on `Sync`.
sync_reader = []
```

全仓库只有这一处提到它——**代码里零个 `#[cfg(feature = "sync_reader")]`**。

它宣称的用途是「下游可以关掉它，以证明没有暗中依赖 `Sync`」。但关掉之后，13 处
`assert_send_sync` 断言**照旧通过**，因为没有任何条件编译控制它们。也就是说这个 feature
从未验证过任何东西。

而它想要验证的性质也不可能这样验证：稳定 Rust 无法在编译期断言「某个类型**不是**
`Sync`」（没有 `impl !Sync`，也没有 reflection 能表达否定）。所以那 13 条断言只可能
证明「是 `Sync`」，不可能证明「关掉 feature 后不是」。

**结论是删掉它。** README 里补了一段说明，避免读者以为我们遗漏了上游的对应 feature：

> the traversal budget is an explicit `&mut Budget` argument rather than `Cell` state,
> which makes `Sync` structural instead of something a feature has to buy. An earlier
> version of this crate declared an empty feature of that name for symmetry with
> upstream; it was removed because **a feature that changes nothing is a claim that
> something was verified when it was not.**

顺带复核 32 位：`--target i686-unknown-linux-gnu` 下 workspace 与 `no_alloc` crate 都
干净（只能编译，不能运行——macOS 无 i686-linux 链接器，见 §5.3）。

### 11.6.32 异步 packed 写出没有对照参考实现

`capnp` 的同步 packed 路径有 `REFERENCE_PACKED` / `REFERENCE_UNPACKED`（由
`capnp convert` 产出），读写两个方向都逐字节对照。

`capnp-futures` 的异步适配器**读**方向也用了这两个常量，但**写**方向只断言「写出的能解码
回来」：

```rust
// 之前
let decoded = read_message_bytes(Cursor::new(&written), ...)?;
assert_eq!(decoded, REFERENCE_UNPACKED);   // 自洽，不证明与 C++ 一致
```

而一个「与自身自洽但与参考实现不同」的编码器会通过这个断言。`pack_one_word` 是两条路径
共用的，所以出问题的概率不高——但测试没在测这件事。

改为先逐字节对照，再解码回来：

```rust
assert_eq!(written, REFERENCE_PACKED,
    "the adapter must produce the same bytes `capnp convert` does");
```

实测：`PackedWrite` 确实产出与 C++ 相同的字节，断言一次通过。变异验证：让
`pack_one_word` 在无压缩运行后多吐一个字节（自洽但仍可解码），这条断言失败。

### 11.6.33 `Resolve` 的四个目标：两个被测，两个没有

`ResolveTarget` 有四个变体，`connection.rs` 的处理是：

```rust
ResolveTarget::Export(id) | ResolveTarget::Imported(id) => Redirect::Export(id),
ResolveTarget::Answer { .. } => 走 pipeline.resolve，
ResolveTarget::Broken(reason) => Redirect::Broken(reason),
```

用例覆盖：`Export` 有（`a_resolved_promise_redirects_its_calls`），`Broken` 有
（`a_broken_promise_refuses_calls`），`Imported` 与 `Export` 共用同一个分支所以一并覆盖。

**`Answer` 没被覆盖。** 补了
`wire::resolve_to_promised_answer(promise, question, transform)` 与一条测试
`an_unknown_answer_resolve_breaks_the_promise`：本侧不持有那个 question 时，promise 必须
报 broken，而不是把它当成某个已知 export。

**另一个分支仍然没有覆盖，原因记录在此而非忽略**：`PromiseResult::Retained` 的处理
（`pipeline.resolve` 返回「结果存在但根是 struct」）。要触发它，本侧必须同时是 callee
（answer 表有条目）和 promise 持有者，且该 answer 的 `result` 字段非空。我尝试了四轮构造
（bootstrap + call 产生 answer、然后自 resolve），`eprintln` 每次都显示走的是 `_` 分支的
「holds no capability」，说明 answer 的 `result` 为 `None`——不是 `Retained`。

**这个分支的语义是对的**（文档 §340-350 明确：非空 transform 需要保留的结果字节与对端的
capability 表，level 0/1 不保留），只是构造它需要的铺垫比这个测试应得的更多。测试撤掉，
事实记在这里。

### 11.6.34 `write_queue` 的失败路径没有测试

`capnp-futures/src/write_queue.rs` 有 5 个测试，全部走成功路径：顺序、队列深度、批量
flush 次数、与异步读者往返、`Send`。**`send` 的三种失败都没测**：

| 失败 | 现有覆盖 |
|---|---|
| 写入失败 → 队列终止 | 无 |
| 排队中但队列已死 → 消息被丢弃 | 无 |
| 队列已终止后再 send | 无 |

补了两条：

1. `a_write_failure_ends_the_queue_and_reports_to_its_sender`——两个消息，第一个写失败。
   断言任务报错、第一个 sender 报错、第二个（排队中从未被写）也不报成功。
2. `sending_after_the_queue_stopped_is_an_error`——队列终止后的 send 必须报错，
   且 `len()` 保持 0。

**第二条测试的断言值得说明**。最初只断言 `is_err()`，变异（吞掉 `accepted` 检查）仍然通过
——因为即使不检查，`written_rx.await` 也会失败，只是报的是另一条消息
（`"dropped this message"` 而非 `"has terminated"`）。两者都是错误，但**只有一条告诉
调用者「队列已死」，而不是「你这条消息丢了」**。

改为断言错误文本含 `terminated` 后，变异被抓到，失败信息直接给出了差异：

```
the error must say the queue stopped, not that one message was dropped:
build failed: the write queue dropped ...
```

**一个副产品**：这也说明 `if !accepted` 那道检查在功能上是冗余的（错误最终都会浮现），
它的价值在于**诊断精度**。测试现在守住了这一点。

### 11.6.35 `write_queue` 的关闭语义：两条只锁契约的测试

`write_queue` 的文档说「The task finishes when every sender is dropped」。补了两条测试：

- `dropping_the_sender_still_writes_what_was_queued`——sender 在消息仍排队时被 drop，
  两条消息都必须写完，且各自的 future 都报成功。
- `a_cloned_sender_keeps_the_queue_alive`——`Sender` 是 `Clone`，只有**最后一个** drop
  才结束任务；一个 clone 还在时，另一个的 drop 不得中断队列。

**诚实标注**：这两条验证的是 `tokio::sync::mpsc` 的语义，不是本 crate 自己写的逻辑。
变异测试抓不到它们——把 `rx.next().await` 换成 `rx.try_recv().ok()` 仍然通过，因为只要
消息已在信道里，`try_recv` 也会成功。真正能破坏这个契约的改动发生在依赖里，不在于此。

所以它们的价值是**锁住对外契约**：如果将来有人把 `mpsc` 换成别的东西，或改掉循环结构，
这两条会失败。它们不证明「我们修了什么」。

这一轮和上一轮的差别值得记：上一轮的错误消息断言**确实**抓到了变异（因为 `if !accepted`
是我们的代码）；这一轮的测试抓不到任何变异。两者都值得写，但性质不同，PLAN 里不该混为一谈。

### 11.6.36 跨语言 demo 发现的 bool 默认值缺陷

写一个 Rust↔C++ demo（Rust 客户端、C++ `EzRpcServer`、20 轮）时，第一轮就失败，而两侧
算出的 MD5 **完全相同**。原因不在 RPC，在生成的访问器：

```rust
pub fn get_ok(self) -> bool {
    self.reader.get_bool_field_mask(0, true)   // 默认值被当成 true
}
```

而 C++ 对同一字段生成的是**无掩码**的 `getDataField<bool>(0)`。于是服务端写 `false`
（`false XOR true = true`），客户端读回 `true`。

**根因在 schema 解析**：编译器为**每个** bool 字段都发一个非空的 `defaultValue` 结构，
用 `hadExplicitDefault` 区分是否声明：

```
noDefault:     defaultValue = (bool = false), hadExplicitDefault = false
explicitTrue:  defaultValue = (bool = true),  hadExplicitDefault = true
```

`read_default` 只检查「`defaultValue` 指针是否非空」，于是两者都进入 bool 分支。而那个
分支读的是 `get_bool_field(0)` —— **byte 0 的 bit 0，也就是判别式的最低位，恒为 1**。

真正的值在 **byte 2**，与 `Int8`/`UInt8` 的默认值同一位置：

```rust
1 => {
    let byte = value.get_u8(2);
    Default::Bool(byte & 1 != 0)
}
```

**现有测试为什么没抓到**：`the_schema_table_records_each_fields_default` 断言了
`boolDefaultTrue`（`Bits(1)`，正确）和 `u8Field`、`kindPlain`（`Zero`），**唯独漏了
`boolField`**——一个没有默认值的 bool。补上后，还原修复会让它失败，
`left: Bits(1)`。

**这个 demo 的价值正在于此**：跨语言跑通暴露了一个只在本项目测试内部自洽的缺陷。两侧都
用我们自己的生成器时，写 `false` 读回 `true` 是一致的——只有对照 C++ 生成的访问器才能
发现默认值不该存在。

### 11.6.37 收到的 capability 无法变成类型化的 client

双向跨语言 demo（第一次 Rust 客户端 / C++ 服务端，第二次反过来）暴露了一个接收侧的
缺口：**方法返回的 capability 无法用生成的 client 调用**。

C++ 那边是直接可用的：

```cpp
VerifySession::Client session = beginResponse.getSession();
session.chunkRequest().setData(...).send().wait(waitScope);
```

我们这边，`take_begin` 交回的是字节，capability 在结果的表里，而：

- `CapTable::get` 返回 `Arc<dyn Capability>` —— 知道怎么 call，不知道实现哪个 interface
- 生成的 `{interface}::Client::new` 要 `connection::Cap`
- 两者之间没有桥

**修法：给 `Capability` 加 `as_cap`**。

```rust
fn as_cap(&self) -> Option<connection::Cap> { None }   // 默认：本地能力，无导出可寻址
```

`impl Capability for Cap` 返回 `Some(self.clone())`——`Cap` **就是**一个 import，这正是
这个 trait 方法的意义。本地实现的对象返回 `None`，因为它没有 export 可指。

生成器随之发射两个方法：

- `{interface}::Client::from_capability(Arc<dyn Capability>) -> Result<Self>`——结果表里的
  槽位直接变成类型化 client
- `{interface}::Client::cap(&self) -> &Cap`——取回内部句柄

**用 `Option` 而不是直接 panic 的理由**：一个本地实现的对象**不能**变成 `Cap`，因为调用它
是直接调用而非发帧。`from_capability` 因此返回 `BuildFailed` 而不是假设。

验证：demo 里 `begin` 返回的 session 用 `from_capability` 重建为
`VerifySession::Client`，成功走完 chunk + finish（`from_capability works: session
verified 77add1d5...`）。另有 `a_returned_capability_becomes_a_typed_client` 覆盖两种情形：
import 的返回 `Some`，本地的返回 `None`。

### 11.6.38 服务端 handler 的回调帧发不出去（已修：根因是 releaseParamCaps）

`capnp-rpc/tests/chat.rs` 是一个覆盖「嵌套 struct + enum + union + struct list +
双向回调」的 RPC 场景，两端都用 `Transport::run` 驱动。**`post` 曾超时，测试以 `#[ignore]`
提交**。当时把它记成「transport 的 fast-path poll 没把帧取走」，**那是误判**。

**真正的因果链**（临时日志复现后确认）：

```text
服务端在 subscribe 里把回调 capability 存进 subscribers
→ subscribe 的 Return 仍带 releaseParamCaps=true（schema 默认）
→ 客户端据此释放自己为回调创建的 export 0
→ 之后 post 触发服务端调用回调（对端 export 0）
→ 客户端 resolve_target 报 “unknown export id” → 客户端 transport 循环结束
→ 服务端 handler 等待的回调答复永远不来 → post 超时
```

也就是说**回调帧并没有「发不出去」**：它在服务端由 `next_outbound` 正常发出，客户端也读到了
（`handle` 进入了 `Inbound::Call`），只是解析目标 capability 时失败。最小形态
`tcp::in_memory::a_server_method_can_call_a_client_capability` 通过，是因为它的 handler
当场调用回调、**不保留**，于是 `releaseParamCaps=true` 无害；一旦像 chat 这样把回调存下来，
缺陷才暴露。真正的区别是「是否保留参数里的 capability」，不是传输。

**协议依据**（`rpc.capnp` 的 `Return.releaseParamCaps`）：这一位是**被调方**的声明——
true 表示「参数里的 capability 我都放掉了，调用方可以释放对应 export」。若被调方保留了一个
（存回调正是标准双向用法），必须置 false；协议原文点明漏设 false 的 level≥1 实现「会很快收到
错误」。C++ 在 `sendReturn()` 里直接 `setReleaseParamCaps(false)`，参数能力由显式 `Release`
管理。本实现之前无条件写 true，等于每次都替「没保留」担保。

**修法**：`connection::RetentionProbe` 在 `dispatch` 构造参数前，对每个 `PeerHosted` 槽记下
`Arc::strong_count` 基线（探针自身持一个 clone）。等 handler 的 future 完成、其 `Params`
析构后，若某槽计数仍不低于基线，说明 handler 自己留下了 clone——即保留了该 capability。
据此把 `Return.releaseParamCaps` 置 false（成功与异常两条 `Return` 都覆盖），否则保持 true
以免泄漏。`wire` 新增 `results_return_with_release` / `exception_return_with_release` 承载
该位。

**为什么用引用计数、而不是让 handler 显式声明**：显式声明要在 `Results` 上加字段，异常路径
无法表达，而且每个保留参数的实现都得记得调用；引用计数与 C++ 的模型一致，且与调用成功与否
无关。这里只做保守的一步——保留时置 false、未保留时仍置 true——所以常见的临时回调不会泄漏
export；被保留的那一个会和所有 import 一样活到连接关闭（本实现尚无按能力粒度的 `Release`，
这仍是已知边界）。

**测试**：`chat.rs` 取消 `#[ignore]`，整条 post / history / 回调链路通过；
`wire` 新增 `results_return_can_keep_or_release_its_params` 与
`exception_return_can_keep_or_release_its_params` 覆盖该布尔位的两个取值；`connection` 新增
`the_retention_probe_sees_a_kept_param_capability` 覆盖探针两个方向。

**验收时发现的另一半**：发送侧修好了，接收侧还漏着。`loop_::read_return` 把
`Return::Exception` 解析成只有 `question_id / reason / retryable` 的变体，**根本没读**
`release_param_caps`；`connection::release_param_exports` 的 exception 分支于是无条件释放。
后果与原来那个 bug 同形，只是换了条触发路径：handler 存下回调、随后失败、回一个
`releaseParamCaps=false` 的异常——调用方照样释放 export，被调方下一次调用仍是
"unknown export id"。

协议依据是这一位**在 union 之外**：`rpc.capnp` 里 `releaseParamCaps @1` 写在 `Return` 的
公共区，`union { results / exception / ... }` 在它下面，所以它对失败同样成立。上游
capnproto-rust 也是这么做的（`rpc.rs` 的异常返回分支显式 `set_release_param_caps(false)`）。

已修：`Return::Exception` 增加 `release_param_caps` 字段，`read_return` 读取它，
`release_param_exports` 在 exception 分支按它决定释放。新测试
`an_exception_return_without_the_flag_keeps_its_params_exports` 先确认过它会失败
（`exports.len()` 是 0 而不是 1），修复后通过。这是 §5 记过的那类错误的又一例：
**同一个不变式在两条路径上各有一份实现，只测一条等于没测**。

变异验证：把 `any_retained` 改成恒 `false`，`chat.rs` 在原来同一行
（`post answers: Elapsed(())`）5 秒超时——说明该测试确实由这个探针驱动，不是被别的修复
顺带救活的。


### 11.6.28 过时的生成代码，以及一次查错仓库

重新生成 checked-in 的 `rpc_capnp.rs`（它比生成器落后好几代修复）暴露了一个真缺陷，也
纠正了一个我自己造的假缺陷。

**假缺陷**：我报告 `ThirdPartyAnswer @14` 是「协议里不存在的消息」，理由是「所有版本的
`rpc.capnp` 都没有」。我查的是 **C++ 仓库**的 `c%2B%2B/src/capnp/rpc.capnp`——那份停在
level 1，因此不含它。实际的来源是 **capnproto-rust 仓库**的 `capnp-rpc/schema/rpc.capnp`：

```capnp
thirdPartyAnswer @14 :ThirdPartyAnswer;  # Call handed off from a third party.
```

标注 **level 3**。生成代码是对的，我的「发现」是查错了仓库。**引用「所有版本」时必须说明
是哪个仓库的版本。**

**真缺陷**：旧 `rpc_capnp.rs` 里**每个 `Message` 的 `init_*` 都没写 union 判别式**。实测：

```text
init_bootstrap()  →  读回 Some(Unimplemented)   // 不是 Bootstrap
```

也就是说生成的 builder 一直在产出类型错误的消息。这解释了一个一直存在的现象：RPC 层的
帧构造全走手写的 `wire.rs`，而不是生成的 builder——**因为生成的是坏的，而因为没有代码
使用它，也就没人发现**。

新测试 `generated_union_builders_write_their_discriminant` 直接验证生成代码的行为。用旧
文件跑，失败信息正是读者会看到的形状：`left: Some(Unimplemented), right: Some(Bootstrap)`。

**教训**：过时的生成代码是隐患的温床。它落后多处修复而不被发现，唯一的原因是「没有代码
用它」。测试必须直接验证生成产物，而不能依赖「有测试间接覆盖」。

### 11.7 codegen 在 RPC 压力下修掉的四个缺陷

RPC 层第一次真正**读取**生成代码，暴露了四个「能编译但读错字」的缺陷。它们都不是
RPC 特有的，而是任何 schema 都会遇到：

1. **枚举字段被当成 struct**。枚举存在数据段（`u16`），struct getter 会跟一个
   从未写入的指针槽。`schema.capnp` 的 `Type` 有 19 个变体，经 `Field` 的 union
   到达，所以整条 schema 管线都受影响。`Type` 现在拆成 `Struct(id)` 与 `Enum(id)`。
2. **group 字段生成成空函数**。`Call.sendResultsTo` 是 group：成员 offset 相对
   **父结构**，判别槽在父结构的数据段。现在 group 生成一个模块，其 `Reader`
   包装父级的同一个 `StructReader`（上游正是 `self.reader.into()`）。group 不生成
   `_list` 模块，因为 group 不能作列表元素。
3. **struct 字段 getter 返回了所在模块的 `Reader`**，而不是目标类型的。形状偶然
   相同时能通过编译，但调用者拿不到目标类型的 accessor。
4. **路径拼出 `self::::Reader`**。旧助手把后缀拼到末段、又单独加 `self::`，于是
   引用兄弟模块时两者叠加。现在拆成 `path_to`（产出模块表达式）与
   `list_module_path`（把 `<T>_list` 放在元素模块旁边）。

### 11.9 Miri 覆盖的边界

`capnp` 整个在 Miri 下跑。`capnp-rpc` 里依赖 tokio runtime 的测试不行：Miri 构造不出
tokio 的 I/O reactor（macOS 上报 `kqueue` 为不可用的外部函数）。因此那两个测试模块在
Miri 下按 `cfg(all(test, not(miri)))` 编译排除，而不是逐个加 `ignore`——前者会让整个
模块悄悄消失，后者至少每条都报「ignored」。字节层面的逻辑（framing、表、wire 构造）
都在不需要 runtime 的测试里，Miri 仍然覆盖它们。注意 `#[tokio::test]` 本身就会构造
runtime（调用 `kqueue`），所以哪怕测试体只做纯流操作，Miri 下也跑不了。

### 11.10.1 为什么用 `std::sync::Mutex` 而不是 `tokio::sync::Mutex`

结论：**库内的 `std::sync::Mutex` guard 从不跨越 `.await`**，所以它不会「持锁等 I/O」。
这是选它的前提条件，也是唯一需要守住的规则。

实测：`capnp-rpc` 里 9 处 `std::sync::Mutex` 字段，它们的临界区全是纯内存的
`BTreeMap`/`HashMap` 增删与 `Vec` push——没有 `.await`，也没有 I/O。脚本检查过每一处
`lock()` 到其作用域结束之间没有 await（两处命中都在测试代码里，且是
`lock().unwrap().clone()` 这种语句内释放）。

对比两种选择：

| | `std::sync::Mutex` | `tokio::sync::Mutex` |
|---|---|---|
| 无争用时开销 | 一次 CAS | 一次 `.await` + 等待队列 |
| 能否跨 `.await` | 不能（会死锁风险） | 能 |
| 阻塞行为 | 短时自旋/阻塞线程 | 让出 worker |

临界区都是纳秒到微秒级，`tokio::sync::Mutex` 的 `.await` 开销反而是净损失。tokio 官方
文档的建议正是这条分界：**短临界区用 `std::sync::Mutex`，需要跨 await 才用
`tokio::sync::Mutex`**。

守住这条规则的测试：`capnp-rpc/tests/bidirectional.rs` 的
`many_calls_keep_one_connection_moving`——200 次调用、每次一个 question、一次 spawn、
一次唤醒，跑在 4 个 worker 的多线程 runtime 上。若有锁会长时间阻塞 worker，这个测试会
变慢或停滞；实测 0.01 秒完成。

**如果将来某处需要跨 await 持锁**，那一处必须换成 `tokio::sync::Mutex`，而不是放宽
这条规则。这个判断依赖「临界区很短」这个事实，所以每次在临界区里加东西都要重新检查。

### 11.10.2 出站队列的两处丢帧（已修）

`next_outbound` 曾经从 `poll_tasks()` 的 `Vec` 里只取第一个元素，**其余直接丢弃**。
一次唤醒若产生多帧（比如服务端同时答复几个 pipelined 调用），就只发出一帧、其余消失。
这在「一次只排一帧」的测试里完全不可见，在突发情形下致命。

同一时期有两个队列：`done`（spawned task 的答复）与 `outbound`（`Cap` 调用产生的帧）。
`next_outbound` 需要同时排空两者，任何一处遗漏都会少一帧。现在合并为一个
`outbound`，并统一由 `queue_outbound` 入队、`take_outbound` 出队。

修法的两个要点：

1. **不丢余帧**：取第一帧后，把其余帧（保持原顺序）插回队首。
2. **通知不丢**：`Notify::notify_waiters` 只唤醒**已注册**的等待者，不存 permit。
   所以 `next_outbound` 必须先 `notified()` 再排空队列——若先查后注册，中间那帧的
   通知会落空，等待者睡到下一个事件。这个顺序有注释，也有测试。

守护测试：`a_burst_of_frames_is_delivered_in_order`（五帧按序送达）与
`a_frame_queued_before_waiting_is_not_lost`（无人等待时先入队的帧仍能取到）。

### 11.10.3 「null 一律等于默认值」这条规则

list 那五处缺陷（§11.10.5）的根因是一条没有写下来的规则：**null 指针表示字段未设置，
读它应得该类型的默认值**。这条规则对每个访问器都成立，不只是 list。

各访问器当前的实现都**恰好**正确，写法却各不相同：

| 访问器 | 默认值 | 实现方式 |
|---|---|---|
| `get_struct` | 空 struct | 靠 `from_pointer` 内部的 null 检查 |
| `get_text` / `get_data` | 空字节串 | 各自显式检查 `is_null()` |
| `get_capability` | 索引 0 | 显式检查，并注明 0 同时表示「无能力」 |
| list 各访问器 | 空列表 | §11.10.5 统一到 `is_pointer_list` / 空列表豁免 |

「恰好正确」到「有意如此」之间的空白，正是 list 那个缺陷存活的原因。所以规则现在
有测试：`every_pointer_accessor_reads_a_null_slot_as_its_default` 逐个读 null 槽并断言
默认值；`a_slot_beyond_the_pointer_section_is_a_default` 覆盖**槽本身不存在**的情形
（与「槽存在但为 null」不同，但对外表现必须一致）。

### 11.10.4 深嵌套的 copy 由 nesting budget 兜住

`copy` 是递归的：跟一个 struct 指针，复制它的 body，再递归进下一层。一条没有深度
限制的链会**爆栈**——那不是可恢复的错误，进程会 abort，调用方拿不到 `Err`。

边界是 budget 的 nesting 额度（`Budget::descend`，只减不增，所以它同时是总预算与
深度上限）。`a_deeply_nested_message_is_refused_not_overflowed` 造一条 2000 层的链，
断言复制以 `NestingLimitExceeded` 失败而不是崩溃；它也会用一个足够大的 budget
（4000）确认失败来自链本身，而不是预算恰好不够。

读路径早有 `nesting_limit_bounds_pointer_chains` 一类测试，但 **copy 的多层 struct
嵌套从未被测过**——而 copy 是 RPC 回传结果与 `unimplemented` 回显的必经路径。

### 11.10.13 `BrokenCap`：存在但拒绝一切的能力

上游有 `new_broken_cap(error)` 与 C++ 的 `newBrokenCap`。这是**能力面**的缺失，与架构
无关：membrane、proxy、解析失败的 promise 都需要一个「存在但拒绝」的对象。

用「没有能力」表达同一件事是另一种陈述，调用方要为同一种情况处理两种形状。本实现
之前只在 `Resolve` 内部造 `Redirect::Broken`，用户无法自己构造一个。

`BrokenCap::new(reason)` 提供这个能力。一处必须说明的差异：`capnp::error::Error` 是
`Copy` 且与 no-heap 构建共用，**不能携带文本**。所以文本存在 `BrokenCap` 里、每次拒
绝时打印，错误值报 `RemoteRecurring`（每次调用都会重演，这是调用方能行动的那一类）。
需要程序化读取文本的调用方应把文本与能力一起持有。

### 11.10.12 使用体验上的两处缺失（照上游模块清单核对）

**`generated_code!` 宏**：生成代码不是手写的，不满足 workspace 提升的 lint，于是每个
`mod` 都要自带一份相同的 `#[allow(...)]` 列表。上游用一行宏把这件事收在一处。已加：

```
capnp::generated_code!(pub mod thing_capnp);
```

**`capnpc::CompilerCommand` 的根导出**：它原在 `capnpc::command::CompilerCommand`，而
上游的 `build.rs` 写的是 `capnpc::CompilerCommand::new()`。照上游写法迁移会得到一个
与重写无关的路径错误。现在两者都能用。

验证方式：`capnpc/tests/generated_code_macro.rs` 建一个真实的临时 crate——
`build.rs` 跑 `capnpc`、`lib.rs` 用宏导入、`#[test]` 读写生成的 reader。这是唯一能
证明宏可用的方式：它的 `include!(concat!(env!("OUT_DIR"), ...))` 只有带 build script
的 crate 才有 `OUT_DIR`，doctest 里跑不了。

### 11.10.11 异步 packed 读（`capnp-futures`）

上游有 `capnp-futures::serialize_packed`（817 行）；本实现之前只有未压缩的流式读，
packed 只在 `capnp` 里以同步形式存在。这是**独占模块缺失**，不是重构。

实现方式是适配器而非新解码器：`PackedRead<R>` 实现 `AsyncRead`、`PackedWrite<W>` 实现
`AsyncWrite`，内部调用 `capnp::serialize_packed` 的 `unpack_next` / `pack_one_word`，
自己只决定**何时**读、**何时**写。解码算术仍在唯一那个已与 C++ 逐字节对齐的实现里。

写侧有一个协议细节：`pack_word` 对全非零 word 返回 tag `0xff`，但 `0xff` 在流里的
含义是「run 开头，后面跟 count」。把那个 tag 当独立 word 发出去，读者会去找一个不
存在的 count。所以 `pack_one_word` 把全非零 word 发成**单 word run**（tag + word +
count 0）——与 `write_message_bytes` 对同一情形的处理一致。

三条性质：

- **可以按需拉取**：一个块的大小只能从它的 tag 算出，所以适配器按块取字节，不会读
  过块边界。
- **跨 await 无状态**：`pending` 与 `ready` 都是字段，取消安全。
- **无 runtime 假设**：不 spawn、不需要 reactor，因此**全部 21 个测试在 Miri 下能跑**
  ——包括读写两侧的 7 个。

两条路径共用同一套验收规则：`read::finish_unpacked` 把已解包的字节交给
`capnp::serialize::frame_length`，所以一条 packed 消息与同等大小的未压缩消息会被
一起接受或一起拒绝。

**过程中的一个反复犯的错**：那份 56 字节的参考数据我手抄了三次，三次都错（少写尾部
的零）。最后用脚本从 `capnp convert packed:binary` 的输出直接生成常量，并把两份
测试各自的副本合并成 `capnp::serialize_packed::REFERENCE_PACKED` /
`REFERENCE_UNPACKED`。手写字节常量应当用工具生成。

### 11.10.10 packed 编码的交叉验证

packed 编码有自己的 writer 与 reader，往返测试抓不住**两边一致地错**：如果 tag 布局
理解反了，编码解码仍然自洽，每一条测试都会通过。

现在有一份来自参考实现的真实字节：`capnp convert json:binary` 与 `binary:packed`
对同一条消息的输出。测试做两件事：

1. **解**：`read_message_bytes` 解出的结果必须逐字节等于 `capnp convert packed:binary`
   的输出——即参考实现自己对同一份 packed 字节的解码。
2. **编**：把解出的字节再打包，必须逐字节等于参考实现打包的那 27 字节。这一条比第
   一条严：不同的 tag 选择也能解出同样结果，只有真的「选同一组 tag」才会字节相同。

写这个测试的过程本身值得记：第一版我把 `json:binary` 的输出当成这条消息的 binary
写进常量，测试失败，看起来像解包 bug。实际是 `json:binary` 与 `packed:binary` 对
**同一个 JSON** 产生了不同的消息（段长 3 vs 6 words）——我拿错了一份 reference。
用 `cmp` 确认两个方向的 C++ 输出彼此一致后，才发现是常量错了、实现是对的。

### 11.10.9 协议层级的对照表（照原文核过）

「哪些消息属于哪一层」之前是凭记忆写的，其中一处错了：`Join` 是 **level 4**，不是
level 3。这张表是按 `rpc.capnp` 每个声明后的 `# **(level N)**` 标注逐项核出来的。

| level | 消息 |
|---|---|
| 0 | `Bootstrap` `Call` `Return` `Finish` `Exception`（以及 `QuestionId`/`AnswerId`） |
| 1 | `Resolve` `Release` `Disembargo` `CapDescriptor`（以及 `ExportId`/`ImportId`） |
| 2 | `SturdyRef` |
| 3 | `Provide` `Accept` `ThirdPartyAnswer` `ThirdPartyCapDescriptor`（三方移交） |
| 4 | `Join`（三方**引入**的认证，比 level 3 更靠后） |

本实现的覆盖：level 0 与 level 1 全部；level 2 及以上未实现。

**C++ 参考实现也只到 level 1**（2026-12 查证）。证据有三条：

1. `c++/src/capnp/rpc.c++` 的 `handleMessage` 只分派九种消息——`UNIMPLEMENTED`、
   `ABORT`、`BOOTSTRAP`、`CALL`、`RETURN`、`FINISH`、`RESOLVE`、`RELEASE`、
   `DISEMBARGO`。没有 `PROVIDE`/`ACCEPT`（level 3）、没有 `JOIN`（level 4），其余
   走 `default:` 回 `unimplemented`。
2. level 3 的 `thirdPartyHosted` 描述符只被当作 vine 透传，注释直说
   `// We don't support third-party caps, so use the vine instead.`——这正是
   `rpc.capnp` 给 level 1/2 规定的降级路径（「may simply send calls to its vine」）。
3. `rpc.h` 里的 `ProvisionId` / `RecipientId` / `ThirdPartyCapId` / `JoinResult`
   只出现在 `VatNetwork` 的模板参数中——接口预留了形状，`rpc.c++` 从不构造这些消息。

所以 level 2/3/4 的缺口不是「我们落后于参考实现」，而是**协议只给了形状、没给内容**：
`SturdyRef`、`ProvisionId`、`RecipientId`、`ThirdPartyCapId`、`JoinResult` 在
`rpc.capnp` 里全是 `AnyPointer`，其内容由各网络自行定义（「All vats in a vat network
must agree on these parameters」）。不同实现之间除非共享同一套参数定义，否则无法互通——
这里没有可对照的互操作目标。

`rpc.capnp` 自己也把 level 1 当作实际目标：「For many applications, level 1 support
will be sufficient」；level 0 是「temporary stepping-stone toward level 1」；level 4
的 join 在「每对 vat 最多一条连接」的网络里「will rarely -- perhaps never -- be
needed」。

**教训**：`Resolve` 曾经被我归进「level 3 与 unimplemented 都合规」，实际是 level 1，
于是它在 PLAN 里以「范围」的面目存在了好几轮，而它是个真实缺口。凭记忆分层会漏掉
必需的消息；对照 schema 原文才能确定。

### 11.10.8 `senderPromise` 与 `Resolve`

`senderPromise` 是 level 1 的描述符：对端说「这个对象我还没有，稍后用 `Resolve` 告诉你
它变成了什么」。调用方可以**立即**对它做 pipelined 调用，那些调用在 `Resolve` 到达前
就发出去了。

之前 `Resolve` 落进 unimplemented 回显，于是 promise 永远停在它最初那个 id 上——而那个
id 从来不是真实 export。实现之后：

- `Connection` 维护一张 `promise_id → 目标` 表（`Export(id)` 或 `Broken(理由)`）。
- `Cap` 每次构造帧前查这张表：已解析就改用新 id，未解析就用 promise id（与 level-0
  对端看到的行为一致）。
- 解析成异常的 promise 让调用**直接**报错，而不是照常发一帧指向不存在的 export。
- `Resolve` 也能指向「某个 answer 的结果里的能力」，这时走已有的 pipeline 表解析。

守卫测试：`a_resolved_promise_redirects_its_calls`（解析前调用失败、解析后成功）与
`a_broken_promise_refuses_calls`。

### 11.10.5 null 指针读成空列表（已修）

Cap'n Proto 里 null 指针表示「字段未设置」。对 list 字段，那是**空列表**，不是畸形
消息。`as_list` 曾经不特判 null：null 的 kind 是 `Struct`（bits 0-1 为 0），
`follow` 把它当 struct 处理，随后 `describing.kind() != Kind::List` 报
**`NotAList`**。

后果是真实的：C++ 实现在不需要描述任何能力时把 `Payload.capTable` 留为 null
（`capnp/tests/foreign_layout.rs` 记录了这份字节），而 `get_cap_table` 不检查
`has_cap_table` 就直接读——于是 `NotAList`。把合法消息当成畸形消息，是只在真实
对端上才暴露的错。

修法五处（同一个缺陷在每一层都出现过一次）：

1. `as_list` 先判断 `is_null()`，返回零元素的 `Void` ListBody。
2. `get_struct_list` 接受「`Void` 且 0 元素」，因为 null 与真正空列表都产生这个形状。
3. `TextList` / `DataList` / `AnyPointerList` / `ListList` 的构造统一走
   `is_pointer_list`，空的列表不要求 `ElementSize::Pointer`。
4. `EnumList` 对空列表跳过 16 位宽度检查。
5. 每个访问器都有自己的宽度检查，所以空列表必须**在每一层**都被豁免——只修一层会让
   缺陷移动到上一层。

守卫测试：`a_null_capability_table_reads_as_an_empty_list`。既有的
`a_null_capability_table_is_absent_not_invalid` 只断言「指针是 null」——**没有测读它**，
所以这个缺陷一直没被发现。

### 11.10.6 `select!` 的取消安全性

`Transport::run` 用 `select!` 在「读下一帧」与「写出站帧」之间切换，每次切换都会取消
另一条分支。两条分支都必须可安全取消：

- **`read_frame`**：取消时它已读入的字节留在 `pending`（结构体字段，不是局部变量），
  下次调用从那里继续。若把已读字节放在局部变量里，每个交错都可能丢半帧。
- **`next_outbound`**：唯一的 await 点是 `notified().await`，此时队列已被排空，取消
  不会丢失已取出的帧——取出的帧**已经返回**给调用方，调用方不一定用它。这里依赖
  「取出即交付」的语义，所以 `next_outbound` 不能做「先取出、再等别的东西」。

守护测试：`a_flood_in_both_directions_loses_nothing`（双向各 300 帧，不同尺寸，
直接驱动 framing）与 `a_server_keeps_serving_while_it_answers`（server 跑真实 `run`
循环，同时收请求与发答复，300 次调用）。

**测试设计的坑**：我最初写成「两侧对称各发 200 次、各自服务」，它必然死锁——一侧
完成配额就停止服务并 drop transport，另一侧还在等答复。真实的 server 服务到对端关闭
为止，所以正确形状是「一侧持续服务，另一侧发固定次数」。

### 11.10.7 framing 算术的单一实现

`capnp-futures` 与 `capnp-rpc::Transport` 都需要「从首字算出这条消息有多少字节」。
之前各写一份，且细节已经分歧：一个硬编码 `SEGMENT_LIMIT = 512`，另一个用
`SEGMENTS_COUNT_LIMIT`；一个先累加再检查 limit，另一个边加边查。

算术现在在 `capnp::serialize`：

| 函数 | 职责 |
|---|---|
| `segment_count(first)` | 校验段数（0 或超限即拒绝），**在任何分配之前** |
| `table_tail_words(count)` | 段表首字之外还有几个 word |
| `frame_length(first, table_tail, word_limit)` | 帧总字节数，含段表与 bodies |

两处 streaming 读取都调它，所以「一个读取器接受的帧」与「另一个接受的帧」定义相同
——这一点由 `computed_length_matches_what_the_reader_consumes` 保证：算出的长度必须
等于 `Reader::total_bytes()`，否则流式读者会读错字节数，而症状是被截断或超长的缓冲，
不是一条被拒绝的消息。

顺带修掉一个顺序错误：`table_tail_words` 曾经在校验段数之前就用段数分配缓冲，一个
声明 600 段的首字会让读者先分配再报 `Truncated` 而不是 `BadSegmentCount`。现在
`segment_count` 单独成函数，调用者必须先校验再算术。

### 11.10 `capnp-futures` 与 `Transport` 的分界

两者都从 `AsyncRead` 分阶段读一条消息，framing 算术是同一套，但职责不同：

| | `capnp-futures` | `capnp-rpc::Transport` |
|---|---|---|
| 依赖 runtime | 无，任何 executor | tokio |
| 一次读多少 | 恰好一条消息，`read_exact` 只消费需要的字节 | 一次 `read` 可能含多帧，余量存在 `pending` |
| 读写并发 | 不涉及 | `select!` 同时推进，否则 await 回调会死锁 |
| 用途 | 嵌入式 / `no_std` 流式读写 | 带 capability 的连接 |

分界的判据是「要不要管连接」：只管字节就用前者，要 capability 和调用就用后者。
`capnp-futures` 全部 14 个测试可在 Miri 下跑（它不建 runtime），`Transport` 的测试
不能——这是两者依赖不同的直接证据。

### 11.11 RPC 的性能画像（2026-12-03 实测）

`bench/src/rpc_bench.rs` 测一次完整 call（best of 5，每次 1000 轮，release，
本机 Apple silicon）：

| 场景 | 每 call |
|---|---|
| `encode`：只构造 params 消息 | ~180 ns |
| `framing`：写一帧 + 读一帧，无连接状态 | ~90 ns |
| `local`：两端在内存 pipe 上，走真实 `Transport::run` | ~11.7 µs |
| `roundtrip`：两端走 loopback socket | ~33.5 µs |

**读法**：`framing` 是地板。`local` 比它高两个数量级，差距不在字节处理——消息只有
一百多字节——而在每次 call 跨任务调度数次（客户端写、服务端读、服务端答、客户端读），
每次唤醒都要过一次 scheduler。`roundtrip` 与 `local` 的差就是两次 socket 往返。

**已试过但没用的优化**：同步能力不 spawn，先 poll 一次直接在同一帧完成（`dispatch`
里的快路径）。它确实省掉了一次 spawn 和一次唤醒，但 `local` 从 10.7 µs 到 11.7 µs
没有可辨变化——瓶颈在传输层的 `select!` 与 pipe 调度，不在任务数量。这个快路径保留
下来了（省资源是真的，语义也一致），但**不能声称它改善了延迟**。

## 12. P9 — 稳定化

- **`no_std + alloc` 轨道：已完成。** `std` 现在隐含 `alloc`；`capnp/tests/nostd/` 是一个独立的
  `#![no_std]` crate，编译并运行消息与 packed 的往返测试。CI 增加了这条检查。
- **纯 `no_alloc` 轨道：已完成（读侧）。** 见 §6.3：段表类型由 `cfg` 选择而非泛型化，
  `Reader<'a>` 保持非泛型，所以 38 处签名一处未改。`capnp/tests/no_alloc` 是一个
  依赖 `capnp` 且*不开任何 feature* 的 `#![no_std]` crate，读 u32 与 text 通过。
  它独立成 workspace root，因为 Cargo 跨 workspace 合并 feature——放进父 workspace
  会让 `std` 从其它成员泄漏进来，无堆路径永远不会被编译。CI 用 `--manifest-path` 构建。
  写侧仍需堆（arena 拥有 `Vec<Segment>`），这是 `alloc` 门控的边界，不是缺口。
- **性能对标：混合读达标，纯标量读不可达标（已论证）。** `bench` 实测：
  - `read u32 + u64 + text`（含指针跟读，即调用方遍历消息的真实形态）：**1.06–1.12x**，达到 M6 的 ≤1.10x 目标；
  - `read u32 + u64 only`（同一 handle 上重复读常量索引）：**~3.9x**（句柄缓存数据段切片之前是 4.8x）。
    `StructReader` 现在构造时就把数据段切成精确切片，字段读取因此只剩**一次**边界检查，
    段表查找与它的错误分支也从每次访问里消失了。这不是读取开销的比值，
    而是「优化器能删掉多少工作」的比值：上游的 `*const u8` 让整个循环折叠为一次加法，
    我们的每次访问都有数据段与 segment 的边界检查，因而保留为真实读取。
    纯 safe 读无法被折叠成常量，这是 G1 的价格而非缺陷。
  - 生成器现在给每个 `pub fn` 发 `#[inline]`（上游同样如此，321 处）：跨 crate 调用
    不内联时，getter 是一次真实调用，实测曾使混合读从 1.06x 恶化到 1.14x。
- **文档：已完成。** `cargo doc --workspace --no-deps --document-private-items` 在
  `RUSTDOCFLAGS=-D warnings` 下零警告；所有公开的 `Result` 函数都有 `# Errors`。
  修掉了 9 处失效的 intra-doc 链接——它们指向改成 safe 写 API 时已移除的
  `Arena::bytes_mut` / `StructBuilder::text_bytes_mut`，以及一个拼错的变体名。
  CI 增加了这一步，否则失效链接会在没有任何提示的情况下积累。
- **发布准备：已验证，并发现一个必须先处理的版本冲突。**
  - 版本已从 `0.1.0` 改为 **`0.29.0`**。原因：crates.io 上已有 `capnp 0.1.34`，
    `0.1.0` 落在它语义化版本的匹配区间内，`cargo package --verify` 会**拉取那个
    别人的 crate** 而不是本地的——`capnpc` 的验证因此在 `capnp` 里报出 7 个与
    本项目无关的编译错误。`0.29.0` 明确表示「针对上游 0.28.3 的替代实现」，
    且不与任何已发布版本冲突。
  - `capnp` 单独 `cargo package --verify` 通过（从 tarball 构建，42 个文件，
    `include!` 用到的 `generated/rpc_capnp.rs` 与 examples 的 schema 都在包内）。
  - `capnpc` / `capnp-futures` / `capnp-rpc` 的验证**必然失败**，直到 `capnp 0.29.0`
    真正发布：它们的依赖在包里只剩 `version = "0.29.0"`（Cargo 发布时不保留 path），
    而 crates.io 上还没有这个版本。这不是缺陷，是发布顺序。
  - 发布顺序即因此固定：`capnp` → (`capnpc` | `capnp-futures`) → `capnp-rpc`。
  - `repository` / `authors` 的占位符已替换为实际值。

---

## 13. 风险登记册

| # | 风险 | 影响 | 概率 | 缓解 |
|---|---|---|---|---|
| R1 | `RefCell` 在 builder 热路径上成为瓶颈 | 高（否则违反"性能接近上游"） | 中 | 早期做 micro-benchmark；必要时用"整段借用 + 批量写"减少 borrow 次数 |
| R2 | D2 的 `Cursor` 参数在 codegen 中产生大量样板 | 中（可维护性） | 中 | 仅**指针类** getter 需要 `Cursor`（标量 getter 不需要，见 §9.2）；且这是「干净签名 + `Sync`」不可能同时成立后的唯一可行解（§5.2.1），样板量是必付成本 |
| R2b | 有人日后试图「优化」成句柄持 `&Cursor` 的无参 getter | 高（功能不可用或破坏 `Sync`） | 中 | 三条实测结论已写入 §5.2.1 与 `cursor.rs` 注释；`tests/send_sync.rs` 有 `handles_at_different_depths_coexist` 守护父子共存 |
| R3 | 上游 API 用户无法迁移（破坏性变更） | 中（生态） | 100%（已知） | 提供 `capnp-compat` 可选适配层，或明确声明这是新库不追兼容 |
| R4 | 32 位 / 大端目标的正确性 | 高 | 中 | CI 加 i686 + miri；`arithmetic_side_effects` lint |
| R5 | canonicalize 的等价性 | 中 | 中 | 直接移植上游 `layout/canonical.rs`（它本身就 safe），逐字节比对 |
| R6 | `no_alloc` 与段表 `Vec` 的冲突 | 中 | 低（已预见） | §6.3 的泛型化方案 |

---

## 14. 里程碑与验收

| 里程碑 | 内容 | 判据 |
|---|---|---|
| M1 | P0–P2 完成 | 读侧完整、与上游交叉测试通过、20 个回归测试中读侧部分全绿 |
| M2 | P4 完成 | 写侧完整、双向互通 |
| M3 | P5 完成 | 用自家 codegen 生成 `schema.capnp` 并自举 |
| M4 | P7 完成 | 异步读写，`write_queue` 无 atomic |
| M5 | P8 完成 | RPC 跑通 upstream 的 hello-world / calculator 示例 |
| M6 | P9 完成 | 性能 ≤1.10x 上游（混合读 1.06x ✅；纯常量索引读不可达标，见 §12）、no_std/no_alloc 可选 ✅、文档齐全 ✅ |

---

## 15. 阶段明细（2026-12-03 收尾）

**结论见 §0**，那里是给读者的摘要。本节是逐阶段的验收明细，供追溯用：计划书是按
阶段写的，早期章节里的「⬜ 待 Px」反映的是写作时的状态，这里的标记已按实际结果更正。

| 阶段 | 状态 | 验收证据 |
|---|---|---|
| P0 地基 | ✅ | workspace + lint + CI，`unsafe_code = "forbid"` |
| P1 wire 解码 | ✅ | 指针/元素/far/边界/预算，含两个发现的真实 bug（见 §5） |
| P2 列表与文本 | ✅ | struct/text/data/primitive/list/enum/capability 列表 |
| P3 恶意输入 | ✅ | `malicious.rs` 15 个用例；`get_data_field_overflow` 论证为类型层面不可达 |
| P4 写入路径 | ✅ | RefCell arena、三种分配器、canonicalize、跨消息 copy |
| P5 代码生成 | ✅ | reader/builder/client/server + 插件，`schema.capnp` 与 `calculator.capnp` 均 `-D warnings` 编译 |
| P6 运行时反射 | ✅ | `StructSchema`/`DynamicStruct`/`ListValue`，且**生成代码自带描述** |
| P7 异步 I/O | ✅ | `read_message_bytes` 分阶段读、packed 双向互通 |
| P8 RPC | ⚠️ level 1 | bootstrap/call/return/finish/release/**resolve**、pipelining（含 transform）、双向 capability（**参数里的回调可被服务端 await**）、descriptor 方向、`Disembargo` 的 senderLoopback 回声；`Provide`/`Accept`（L3）、`Join`（L4）与 `Disembargo.accept` 回显 unimplemented |
| P9 稳定化 | ✅ | 混合读 1.06x、`no_std+alloc`、纯 `no_alloc` 读侧、文档零警告、打包验证到发布顺序 |

**两项标记为 ⚠️ 的部分都是范围而非欠账**：

- P6 的反射只覆盖「手写 schema 描述」的路子。生成代码产出 `StructSchema` 需要把
  字段名与偏移也写进生成文件，与「生成代码简洁」有张力；`dynamic_list` 同理。
- P8 只做 level 1。`Provide`/`Accept`（level 3）与 `Join`（level 4）都是可选层级，`Disembargo`
  的 `accept` 形式都是协议的可选层级，回显 unimplemented 是协议允许的应答。
  `Disembargo` 本身的 `senderLoopback` 已经应答：本实现把所有 pipelined call 在发出
  该 promise 的 `Return` 之前派发完毕，因此禁运到达时没有在途调用，回声就是全部响应。
  这里有一个只有在对照 C++ 时才会暴露的坑——`Disembargo` 只声明 **1 个数据 word**，
  `context` 是 group，id 在 u32 槽 0、判别式在 u16 槽 2；写成「槽 3」会越界。

**M1–M6 全部达成**，判据见 §14。唯一没有按原样达标的是 M6 的「性能 ≤1.10x」：
混合读（真实调用形态）是 1.06x，达标；纯常量索引读不可达标，因为那衡量的是优化器
能删除多少工作，而 safe 读无法被折叠成常量——PLAN §12 记录了这个论证。

