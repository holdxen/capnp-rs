# FORK_PLAN：fork 上游 capnproto-rust，做安全、多线程、显式预算的版本

> 状态：初稿完成，可以按阶段零开工。§11 列着需要拍板的事项。
>
> 基线：`capnproto-rust` @ `a90767f7`（`capnp-v0.28.3` 之后第 2 个提交；`capnp` 0.28.3、
> `capnp-rpc` 0.28.1、MSRV 1.87、edition 2024）。
> 文中的 `路径:行号` 指上游检出里的位置，也就是 fork 的起点；带 `capnp-rs/` 前缀的指本仓库。
>
> 事实的来源分三种，文中分别标明：对照代码核实的、实验验证的（附录 A）、只读审计得出的（§6.3、附录 B）。
> 第三种是读源码的结论，没有编译验证，其中 7 处已抽查属实。

## 0. 一页摘要

做法：fork 上游，保留它的模块结构、公开 API、生成器和测试套件，在它上面做三次改动。
每次改动结束时，仓库都是全部测试通过、可以发布的状态。

| 阶段 | 改动 | 对 API 的影响 |
|---|---|---|
| 一 | 去掉 `unsafe` | 无。上游测试原样通过 |
| 二 | 去掉 `Cell`，遍历预算改为显式传入 | 读侧跟随指针的方法多一个 `&mut Budget` |
| 三 | RPC 改用 `Arc` 和锁，支持多线程 | 只影响 RPC：server 实现里的 `Rc` 换成 `Arc`，方法返回的 future 要 `Send` |

顺序的理由：核心目标（API 等于上游加一个参数）在前两个阶段落地；RPC 改多线程是风险最高、
与上游差异最大的一步，放在最后，前两步的成果不依赖它。

结果：

- 写侧与上游逐字一致，生成码里所有 setter 一个字不改。
- 读侧等于上游加一个参数。
- 生成码由上游的生成器产出，只有读访问器和 `Server` trait 两处不同。

与上游仍然不一样的地方全部列在 §2，清单之外没有差异。

选多线程有一条长期代价：阶段三之后 `rpc.rs` 与上游的差异很大，以后合并上游修复的成本会明显变高（§9）。

## 1. 目标与非目标

目标：

- **G1** 四个 crate 都是 `#![forbid(unsafe_code)]`。
- **G2** `capnp` 的消息层没有 `Cell`、`RefCell`、`Rc`、锁和原子；reader 句柄 `Send + Sync`。
- **G3** `capnp-rpc` 的句柄线程安全：`RpcSystem`、`Client`、`Request`、promise 都是 `Send + Sync`，
  能放到多线程执行器上；server 实现用 `Arc<Self>`；不绑定具体执行器。
- **G4** 与上游的 API 差异收敛到 §2 这一份清单。
- **G5** wire 格式与上游逐字节兼容。

非目标：

- 不新增协议能力。上游没有的（level 2+、membrane 等）也不做。
- 不改 `Error`、`Result`、`Word` 的语义。
- 不追求比上游快，只要求不明显变慢（§8）。
- server 方法在线程池上并行执行不在本计划内（§6.1、§11）。
- 不在本计划里决定发布名和版本号（§11）。

## 2. 与上游的最终差异清单

这张表就是 fork 的契约。每落地一条，同步写进 fork 仓库的 `FORK.md`。

**A 类：有意的设计差异**

| # | 差异 | 上游 | fork | 原因 |
|---|---|---|---|---|
| A1 | 读侧跟随指针的方法多一个参数 | `get_name()` | `get_name(&mut budget)` | 预算由调用方显式持有，reader 才能没有内部可变性 |
| A2 | 复制型 setter 多一个参数 | `set_people(value)` | `set_people(&mut budget, value)` | 它要遍历源消息，是一次读。只有 struct、list、AnyPointer 字段如此；text、data 的 setter 不变 |
| A3 | RPC 的线程安全约束 | `Rc`；trait 和闭包没有 `Send` 约束 | server 是 `Arc<Self>`，方法 future `+ Send`；`VatNetwork`、`Connection` 等 trait 和四个接受闭包的函数加 `Send`；`OutgoingMessage::send` 返回 `Arc<message::Builder>` | 多线程 |
| A4 | 指针元素 list 的迭代 | `for t in text_list?` | 按下标 `get(i, &mut budget)` | 每个元素都要跟指针，`Iterator::next(&mut self)` 拿不到 budget。struct、primitive、enum、bool list 的 `iter()` 不变 |
| A5 | feature 列表 | 有 `sync_reader`、`unaligned` | 都删除 | `sync_reader` 被 A1 取代；段变成纯字节切片后不再有对齐要求 |

**B 类：安全 Rust 做不到，只能放弃或换形态**

| # | 差异 | 上游 | fork | 原因 |
|---|---|---|---|---|
| B1 | 分配器 trait | `allocate_segment` 返回 `(NonNull<u8>, u32)`，另有 `deallocate_segment` | 返回自有的已零化缓冲 | 公开 trait 里不能有裸指针 |
| B2 | 借用调用方内存的两个分配器 | `ScratchSpaceHeapAllocator`、`SingleSegmentAllocator` 包装 `&mut [u8]` | 改为拥有缓冲，拷进拷出 | 自引用结构在安全 Rust 里做不出来 |
| B3 | 多字节 primitive list 的 `as_slice()` | 对齐时返回 `&[T]` | 没有。`u8`、`i8` 保留 | `&[u8]` 转 `&[u32]` 需要对齐断言 |
| B4 | `Word::words_to_bytes`、`words_to_bytes_mut` | 公开函数 | 删除 | 它们就是把 `[Word]` 当字节看的 `unsafe` 视图 |

**C 类：生成码的差异**

| # | 差异 | 上游生成 | fork 生成 |
|---|---|---|---|
| C1 | reader 访问器和 trait 实现 | 无 budget | 带 `budget` 参数（A1、A2 在生成码里的体现） |
| C2 | 嵌入的消息常量 | `static X: [capnp::Word; N] = [word(..), ..]` | 字节数组。安全代码没法把 `[Word]` 当字节读 |
| C3 | 生成的 `Server` trait | `: 'static`，future `+ 'static`，`Rc<Self>` | `: Send + Sync + 'static`，future `+ Send`，`Arc<Self>` |

不受影响、特意核对过的：

- 带指针默认值的访问器生成的是 `Some(&_private::DEFAULT_X[..])`，常量变成字节数组后这段文字不用改。
- `ReaderSegments`、`SegmentArray`、`OutputSegments` 在上游本来就是字节切片。
- `Reader::canonicalize() -> Vec<Word>` 可以保留。

## 3. 阶段零：准备

1. **Fork。** 保留上游完整提交历史，基线钉在 `a90767f7`。
2. **先量基线，再动代码。** 在固定机器上跑一遍全部测试、上游 CI 的 feature 组合、
   `benchmark` 的三个用例（eval、carsales、catrank），数字写进 `FORK_BASELINE.md`。
   之后每个阶段都和它比。
3. **CI。** 沿用上游 `ci.yml`（构建、测试、feature 组合、miri、msrv、fmt、clippy），加两样：
   - 一个 `safety-contract` job（从本仓库 `capnp-rs/.github/workflows/ci.yml` 搬）。它分阶段收紧：
     阶段二起 `capnp/src` 禁 `Cell`、`RefCell`；阶段三起 `capnp-rpc/src` 禁 `Rc<`、`RefCell`、`Cell<`。
     `unsafe` 已由 `forbid` 保证，不需要 grep。
   - clippy 把 `await_holding_lock` 设为 deny。它是阶段三「不持锁跨 `.await`」的第二道网，
     第一道是编译器（§6.4）。
4. **差分测试脚手架。** 新建一个测试 crate，把上游 0.28.3 以别名
   `capnp-upstream = { package = "capnp", git = .., tag = "capnp-v0.28.3" }` 引进来。
   本仓库的 `capnp-rs/bench/Cargo.toml` 已经这么做过。
5. **`FORK.md`。** §2 的清单加每条对应的代码位置。规则沿用本仓库 `STATUS.md` 的做法：
   差异落地的同一个提交里更新它。

## 4. 阶段一：去掉 `unsafe`，API 不变

### 4.1 范围

`capnp/src` 里 173 处 `unsafe`（不含生成的 `schema_capnp.rs`）：

| 文件 | 处数 | 内容 |
|---|---|---|
| `private/layout.rs` | 122 | 句柄里的裸指针，以及 `wire_helpers` 的 29 个函数 |
| `private/arena.rs` | 20 | arena trait 返回 `*const u8` / `*mut u8` |
| `message.rs` | 17 | 三个分配器，根指针 |
| `data.rs`、`primitive_list.rs`、`lib.rs`、`constant.rs`、`private/layout/canonical.rs`、`serialize/no_alloc_buffer_segments.rs` | 12 | `&[u8]` 与 `[Word]` 互转、对齐切片 |
| `private/layout_test.rs` | 2 | 测试 |

`capnp-rpc`、`capnp-futures` 是 0 处，`capnpc` 2 处。

### 4.2 目标形态

- **段是字节。** 读 `&[u8]`，写 `&mut [u8]`，长度是 8 的倍数。`Word` 仍是公开类型，
  `word()` 保留，但 crate 内部不再用 `[Word]` 存段。
- **句柄带位置。** `PointerReader`、`StructReader`、`ListReader` 把 `*const u8` 换成
  `(segment_id, offset)`，builder 同理。句柄的生命周期、`Copy`、按值消费、`reborrow` 全部不变。
- **arena 变成安全 trait。** `ReaderArena::get_segment(&self, id) -> Result<&[u8]>`，
  `BuilderArena::get_segment_mut(&mut self, id) -> &mut [u8]`。
- **分配器返回自有缓冲**（B1、B2）。

为什么写侧签名能一个不改：上游的 builder 句柄是线性传递的，一个 `&'a mut dyn BuilderArena`
在句柄之间按值移动或 `reborrow`，任何时刻只有一个。它的 `unsafe` 只用在「把偏移换成裸指针再读写」
这一层。逐个核对过写侧入口：`get_pointer_field(self, ..)`（`layout.rs:3606`）、
`get_struct_element(self, ..)`（`layout.rs:3875`）、`get_pointer_element(self, ..)`（`layout.rs:3899`）
都是消费式的。附录 A 是一个 60 行的模型，在 `-D unsafe_code` 下保持了这些签名并跑通。

唯一要改接收者的是内部方法：`set_data_field(&self, ..)`、`as_raw_bytes(&self) -> &'a mut [u8]`
（`layout.rs:3912`）改成消费或 `&mut self`。它们是 `pub(crate)`，外部看不到。

### 4.3 步骤

1. **先改生成器，再动运行时。** `capnpc/src/pointer_constants.rs` 的 `word_array_declaration_aux`
   是唯一产出 `[capnp::Word; N]` 的地方，`ENCODED_NODE` 和指针常量都走它（C2）。
   - 运行时先加一个收 `&'static [u8]` 的 `GeneratedCodeArena` 构造函数，旧的暂时保留。
   - 生成器改成产出字节数组。
   - 用此时还能跑的运行时执行上游的两个 regenerate 脚本，提交新生的
     `schema_capnp.rs`、`rpc_capnp.rs`、`rpc_twoparty_capnp.rs`。
   - 删掉旧构造函数。

   这一步必须最先做：存储变成字节之后，就没有安全办法把 `[Word; N]` 常量当消息读了。
2. **存储改字节。** `private/arena.rs`、`serialize.rs` 的 `OwnedSegments`、`message.rs` 的
   `BuilderSegment`。
3. **`WirePointer` 改成纯函数。** `layout.rs` 开头约 400 行。现在它的方法拿 `*const Self` 做指针算术；
   改成对解码出来的两个 `u32` 运算，返回偏移量。
4. **移植 `wire_helpers`。** `layout.rs:397`–`2842`，2446 行，29 个函数逐个改：
   每一个 `unsafe { (*ptr).. }` 换成边界检查的切片访问。
5. **句柄方法。** `layout.rs:2843`–`4044`，1202 行。
6. **外围。** `data.rs`、`text.rs`、`primitive_list.rs`、`constant.rs`、`introspect.rs`、
   `private/layout/canonical.rs`、`serialize/no_alloc_buffer_segments.rs`、`message.rs` 的分配器、
   `lib.rs` 的 `Word`。
7. **收口。** 四个 crate 加 `#![forbid(unsafe_code)]`。`Word::words_to_bytes` 的调用方
   （`capnp/tests` 里 14 个文件、`capnpc/test/test.rs`、`benchmark/benchmark.rs`、
   `capnp-futures` 里两个文件、`capnp/fuzz` 里两个 target）换成逐字转换的安全辅助函数。
8. **处理保不住的能力。** 5 个测试文件按新形态改写，原因写在文件头：
   `primitive_list_as_slice.rs`、`primitive_list_as_slice_unaligned.rs`（B3），
   `scratch_space_heap_allocator.rs`、`single_segment_allocator.rs`、
   `serialize_read_message_no_alloc.rs`（B1、B2）。

### 4.4 移植参照

本仓库的 `capnp-rs/capnp/src/wire/` 和 `capnp-rs/capnp/src/message/` 是同一套 wire 格式的安全实现：
指针解析、far pointer、inline composite、规范化、就地扩容，都有现成算法和测试用例，可以搬。
它的句柄设计（索引句柄加显式 `&mut Arena`）不搬。

### 4.5 验收

- **测试。** 上游各 crate 的 `tests/` 或 `test/` 目录下共 169 个测试函数全部通过：
  `capnp` 43、`capnpc` 80、`capnp-futures` 6、`capnp-rpc` 40。crate 内部的单元测试另算
  （`capnp-rpc` 有 22 个）。除上面 5 个改写的文件外，测试代码不改。
- **差分。** 对随机生成的消息，fork 与 `capnp-upstream` 序列化出的字节完全相同；
  fork 读上游写出的样本，与上游自读的结果相同；`canonicalize` 结果相同。
- **外部校验。** `capnp decode` 能解 fork 写出的消息；上游的
  `capnp-rpc/examples/calculator/test_client_and_server.bash`（C++ 与 Rust 互通）仍然通过。
- **miri。** 沿用上游 miri job 的全部组合（默认、无默认 feature、32 位）。
- **性能。** `benchmark` 三个用例对比阶段零的基线：读路径退化目标在 10% 以内，
  写路径记录数字。超出目标先定位原因，再进阶段二。

### 4.6 风险

| 风险 | 应对 |
|---|---|
| 边界检查让热路径变慢 | 保留 `#[inline]`；句柄构造时把数据段切片一次（本仓库 `capnp-rs/capnp/src/message/struct_reader.rs` 的做法），之后每次字段读取只有一次比较 |
| 移植时写错 wire 细节 | 差分测试、miri、上游 `capnp/tests` 里的越界和溢出回归用例三重覆盖 |
| 自举顺序出错 | 步骤 1 严格先行；每一步 `cargo test -p capnp -p capnpc` 通过后再往下 |

## 5. 阶段二：去掉 `Cell`，读侧加 budget

### 5.1 范围

`Cell` 只有一个来源：`private/read_limiter.rs` 的 `ReadLimiter`。预算的咨询点很集中：
`arena.rs:195` 的 `can_read`，`layout.rs` 里 4 处 `amplified_read`，`canonical.rs` 里 3 处。

扩散出去的是调用方。按模式粗数：手写代码约 310 处（`capnp/src` 226，其中 `layout.rs` 27；
`capnpc/src` 26；`capnp-rpc/src` 56；`capnp-futures/src` 2），测试和示例约 170 处，
加上全部生成码（重新生成）。

### 5.2 设计

- **新类型 `capnp::message::Budget`。** 两个普通整数：剩余字数和嵌套上限。
  `Budget::default()` 等于上游默认（8M 字、嵌套 64）。另有 `Budget::unbounded()`
  和 `Budget::from(&ReaderOptions)`。名字可以再商量。
- **`ReaderArena` 不再持有 limiter。** `ReadLimiter` 和 `sync_reader` 一起删除。
- **`ReaderOptions` 保留。** `Reader::new(segments, options)`、`read_message(read, options)`
  签名不变，options 作为普通数据存在 reader 里，`Reader::budget()` 据此铸出一个新的 `Budget`。
  上游调用点不用改，只多一行 `let mut budget = message_reader.budget();`。
- **layout。** `PointerReader::{get_struct, get_list, get_text, get_data}(self, budget, default)`，
  `StructReader::total_size(&self, budget)`。不跟指针的不变：`get_data_field`、`get_pointer_field`、
  `has_*`、group getter、`get_struct_element`。嵌套上限本来就随句柄走，照旧。
- **trait。** `FromPointerReader::get_from_pointer(reader, budget, default)`，
  `SetterInput::set_pointer_builder(builder, budget, input, canonicalize)`。
- **生成码。** 指针字段的 reader getter、`which()`、`total_size()` 和 trait 实现带 `budget`（C1）。
  setter 里只有参数是 reader 且要深拷贝的暴露 `budget`（A2）；text、data 的 setter 签名不变，
  内部传一个用不到的 budget。
- **可信的静态数据用内部预算。** 生成的 schema 节点、指针常量、`Introspect`、
  `constant::Reader::get()` 内部用无限预算，签名不变。理由：这些字节是编译器输出，对端影响不了。
  生成器自己读 request 的 26 处同理。
- **RPC。** 每条入站消息自带一个 `Budget`，归该消息的包装对象所有；`get_body()` 等读入口加参数。

### 5.3 步骤

1. 加 `Budget`，`ReaderArena` 去掉 limiter；layout 的读方法先收一个不用的新参数，全仓库编译通过。
2. 把 `can_read`、`amplified_read` 接到传入的 `Budget` 上，删 `ReadLimiter`。
3. 改 `traits.rs` 和各 list、`text`、`data`、`any_pointer`、`dynamic_*`、`capability`、`message` 模块。
4. 改生成器，重新生成全部生成码。
5. 改 `capnp-rpc` 的读入口和测试。
6. 改测试和示例。把四个上游示例相对上游源码的 diff 存进 `docs/port-diffs/`。
7. CI 的 `safety-contract` job 加禁 `Cell`、`RefCell`。

### 5.4 验收

- 全部测试通过。
- 上游示例和 `capnpc/test/test.rs` 相对上游的 diff 只有三类：读侧加参数、复制型 setter 加参数、
  多一行取 budget。
- 新增测试静态断言 `message::Reader<S>` 和生成的 reader 句柄是 `Send + Sync`。
- 上游原来要开 `sync_reader` 才跑的断言，并进默认路径。
- 「预算耗尽时每个跟随指针的 getter 都返回错误」的遍历测试通过。

### 5.5 风险

漏改某条读路径，导致它不计费。应对：改造后 `layout.rs` 里每个计费点都只能通过传入的
`&mut Budget` 计费，这是类型系统保证的；再加 5.4 最后一条的遍历测试。

## 6. 阶段三：RPC 改用 `Arc` 和锁

### 6.1 目标

- `RpcSystem<VatId>` 是 `Send`，可以 `tokio::spawn`，不绑定执行器。
- `Client`、生成的 client、`Request`、`RemotePromise`、`Response`、`Disconnector` 是
  `Send + Sync`，capability 可以跨任务、跨线程克隆和使用。
- server 实现是 `Arc<Self>`，方法返回的 future 是 `Send`。
- 协议行为不变。

这个阶段做到的「多线程」是：句柄可以跨线程使用，`RpcSystem` 可以放在多线程执行器上。
协议任务和 server 方法的 future 仍然只在驱动 `RpcSystem` 的那一个任务上运行，这一点和上游相同。
上游的 `TaskSet` 把所有任务装进一个 `FuturesUnordered`，只在 `RpcSystem::poll` 里被轮询
（`task_set.rs:151-216`、`lib.rs:382-390`）。让 server 方法在线程池上并行执行是另一件事，
见 §11 第 3 项。

### 6.2 `capnp` 里的 hook 层

这些改动在 `capnp/src/capability.rs` 和 `capnp/src/private/capability.rs`，不涉及协议逻辑：

| 改动 | 位置 |
|---|---|
| `capability::Rc` 别名改名 `Arc`，定义换成 `alloc::sync::Arc` | `capability.rs:457` |
| hook trait 加 `Send + Sync` 超 trait：`ClientHook`、`PipelineHook`、`RequestHook`、`ResponseHook`、`ParamsHook`、`ResultsHook`、`Server` | `private/capability.rs`、`capability.rs:461` |
| `Promise` 装箱的 future 加 `Send` | `capability.rs:62` |
| `FromServer<S>` 要求 `S: Send + Sync + 'static` | `capability.rs:475` |

别名保留原名也能让生成码一字不改，但那样 `Rc` 这个名字指向 `Arc`，用户照着写会写错，所以改名。
生成器对应 6 处文字（`codegen.rs:2579, 2603, 2809, 2824, 2858, 2866`），加 `Server` trait 的
`Send` 约束（C3）。

### 6.3 审计结论

对 `capnp-rpc/src` 做了一次只读审计，结论决定了这一阶段的做法。数字是读源码数出来的，没有编译验证。

| 发现 | 数字 | 含义 |
|---|---|---|
| borrow 跨 `.await` | 0 处 | 上游的临界区本来就是同步的，替换后由编译器守住 |
| 用户 server 方法在 guard 内运行 | 0 处（`local.rs:478-491` 先放开锁再 dispatch） | 最危险的一类调用不存在 |
| 非测试的 borrow | 187 处：短临界区 130，锁内有 crate 之外的代码或 drop 57 | 后 57 处要逐个看 |
| 不同的 `RefCell` 内部类型 | 31 种（附录 B.1） | 每种变成一把锁 |
| 嵌套借用 | 36 对（附录 B.3） | 需要一份全局锁顺序 |
| 文字上顺序相反的嵌套 | 2 组 | 直接替换会死锁，必须重排 |
| 同一个 cell 重复借用 | 2 处（`rpc.rs:3179-3185`、`3214-3220`） | `RefCell` 的共享借用可以叠，`Mutex` 会锁死自己 |
| `Rc<Cell<bool>>` | 1 个字段，6 处读写 | `Finish` 和 `Return` 之间的先查后做，依赖单线程顺序 |

57 处里，用户 transport 的方法在锁内被调用的约 25 处，hook 方法约 20 处，带 `Drop` 的值在锁内被
释放约 10 处（有重叠）。完整清单在附录 B.2。

### 6.4 设计

**结论：逐处替换可行，但不是纯类型替换。** 31 种 cell 各自换成一把锁，函数结构保持上游的样子；
在此之上做下面四件事。

**1. 锁的选型。** 上游用共享借用的地方保留多读语义，用 `RwLock`；其余用 `Mutex`。
标准库的 `RwLock` 读锁不可重入，所以同一把锁不允许加第二次，这是第 3 条里要改的。
所有加锁走同一个辅助函数，锁中毒按连接失败处理，不忽略。

**2. 全局锁顺序，并且让违反立刻暴露。**
- 以审计出的 36 对嵌套为准排一个全序，写进 `FORK.md`。每改一个 cell 就把它的级别填进去。
- 加一层测试期启用的包装：每个 cell 带一个级别，同一线程里获取的级别必须严格递增，
  同一把锁不许重入；违反就 panic，并报出两个 cell 的名字。
  效果是死锁变成测试里带名字的失败，和上游 `RefCell` 报 already borrowed 一样。
- 不持锁跨 `.await` 由编译器保证：所有 RPC future 都要求 `Send`，而 `MutexGuard` 是 `!Send`
  （已在本机 rustc 1.100 验证）。clippy 的 `await_holding_lock` 是第二道网。

**3. 必须手工重排的点。** 做法都一样：在锁里把需要的数据拷出来，或者把对象移出来，放开锁再做下一步。
上游在 `disconnect()`（`rpc.rs:586-593`）、`resolve_exported_promise`（`rpc.rs:1417-1418`）、
`local.rs:478-484` 已经是这个写法，照此推广。

| 类别 | 位置 |
|---|---|
| 顺序相反：`PromiseClient` 的 cell 对 `connection` | `rpc.rs:574`、`890`、`2263` 在 cell 锁内进入 `resolve()`，后者拿 `connection`（`3018`、`3037`）；`rpc.rs:924` 反过来 |
| 顺序相反：client 的 cell 对 `client_downcast_map` | `rpc.rs:3138`、`1334` 先 map 后 cell；`rpc.rs:3198`、`3236` 先 cell 后 map |
| 同一 cell 重复借用 | `rpc.rs:3179-3185`、`3214-3220` |
| 锁内 drop | `rpc.rs:1231-1248`（`release_export`）、`1217`、`835`、`1368`；`reconnect.rs:118`、`141`；`queued.rs:59`、`67`、`142`、`212`、`221`、`222`；`sender_queue.rs:68`；`task_set.rs:99`；`rpc.rs:3097-3106`（`PromiseClient::drop` 可能借用正在析构的 cell） |
| 锁内调用户回调 | `task_set.rs:183`：`task_failed` 在 reaper 锁内调用户的错误处理函数和 `disconnect()` |
| 在别的锁内调 transport | `rpc.rs:814`（`answers` 锁内 `send()`）、`1107`（`questions` 锁内 `send_unimplemented`）、`2017`、`2350` |
| `Finish` 与 `Return` 的竞争 | `received_finish`（`rpc.rs:259`、`845`、`1223`、`2438`、`2662`、`2696`）从 `Rc<Cell<bool>>` 变成 answer 条目里的状态，判断和写入都在 `answers` 锁内完成。上游被注释掉的 `release_on_cancel`（`capnp-rpc/test/test.rs:563-595`）与此有关，届时重新启用 |

每一处重排都要回答同一个问题：放开锁之后，另一个线程可能插在中间，协议会不会被破坏。
回答记进 `FORK.md`。这是这一阶段真正需要人判断的地方。

**4. transport 的契约。** 约 25 处在 `connection` 锁内调用用户的 `Connection`、`OutgoingMessage`
方法（`new_outgoing_message`、`get_body`、`send`、`receive_incoming_message`、`new_stream`）。
上游同样这样调用，只是违规时表现为 panic。fork 把它写进 `Connection` 的文档：
这些方法内不得回调同一个 vat 的 RPC 对象。第 2 条的包装在测试期把违规变成 panic。
`twoparty` 自带的实现不回调，不受影响。

### 6.5 步骤

1. `capnp` 的 hook 层（6.2），生成器的 6 处 `Rc` 和 `Server` trait 的 `Send`。此时 `capnp-rpc` 还编不过。
2. 加锁包装和顺序检查器；先改不带协议逻辑的模块：`broken.rs`、`sender_queue.rs`、`split.rs`、
   `task_set.rs`、`flow_control.rs`、`reconnect.rs`、`twoparty.rs`，以及 `capnp-futures` 的 `write_queue.rs`。
3. 改 `queued.rs`、`local.rs`。
4. 改 `rpc.rs`：先做 6.4 第 3 条的重排，再做其余的类型替换。
5. `TaskSet` 装箱的 future 加 `Send`；公开 trait（`VatNetwork`、`Connection`、`OutgoingMessage`、
   `IncomingMessage`、`FlowController`、`SetTarget`）加 `Send`；`RpcSystem<VatId>` 要求 `VatId: Send`；
   四个接受闭包的函数（`set_background_error_handler`、`new_future_client`、`auto_reconnect`、
   `lazy_auto_reconnect`）加 `Send`；`OutgoingMessage::send` 的返回值改成 `Arc`。
6. 上游的 63 个 RPC 测试在原来的 `LocalPool` 上跑通。
7. 加多线程测试（6.6）。
8. CI 的 `safety-contract` job 对 `capnp-rpc/src` 加禁 `Rc<`、`RefCell`、`Cell<`。

验证点：第 4 步之后，如果顺序检查器暴露出审计清单之外的问题，先把它们补进 6.4 再继续。

### 6.6 测试

- **不退化的底网。** 上游的 RPC 测试共 63 个：`test/test.rs` 34、`reconnect_test.rs` 3、
  `disconnector_test.rs` 2、`tests/task_error_handler.rs` 2、crate 内单元测试 22。
  它们用真实的 `twoparty::VatNetwork` 接一对字节管道，两个 vat 跑在同一个 `LocalPool` 上；
  `rpc_top_level` 把 server 端放在单独的操作系统线程上。这套保持不动，确定性不变。
- **`Send + Sync` 断言。** 对 6.1 列的每个公开类型做静态断言。
- **多线程测试。** 每个 async 测试都带截止时间，并跑在多线程执行器上。本仓库的教训是：
  单线程运行时上测试一旦死锁，`timeout` 本身也不会触发（`capnp-rs/PLAN.md:1514-1518`）。
  至少覆盖这些场景：
  - 两个 vat 各在一个操作系统线程上；
  - 多个线程同时对同一个 capability 发调用；
  - pipelining 链；
  - server 回调客户端的 capability；
  - 调用挂起时断开连接；
  - 调用挂起时丢弃 promise；
  - `Finish` 与结果发送同时发生；
  - server 方法 panic；
  - 从另一个线程调用 `Disconnector`。
- **锁顺序检查器**在以上所有测试里打开。
- miri 不覆盖依赖执行器的 RPC 测试（本仓库 `capnp-rs/PLAN.md:42` 记录了原因），这一阶段不靠 miri。

### 6.7 风险

| 风险 | 应对 |
|---|---|
| 审计是读源码得出的 | 第 2、4 步之后由编译器和顺序检查器确认；清单外的发现先补进 6.4 |
| 靠单线程执行顺序才成立的协议不变式，多线程下被打破 | 底网、多线程测试；`Finish` 与 `Return` 的竞争单独立项 |
| 重排时放开锁，改变了帧的先后 | 每一处重排都回答 6.4 第 3 条末尾的问题，记录在 `FORK.md` |
| 以后合并上游修复成本高 | 已接受的代价。改动尽量集中在类型、辅助函数和 6.4 列出的点上 |

## 7. 阶段四：收尾

- 文档：README、各 crate 文档、`FORK.md` 定稿；一份从上游 0.28.3 迁移到 fork 的指南，
  内容就是 §2 的清单加例子。
- 基准：读、写、RPC 往返三项与基线对比，写进文档。
- 本仓库（capnp-rs）：把上游没有的测试用例迁到 fork，然后标记归档，README 指向 fork。
  迁移前要逐个核对语义。已有一处存疑：审计读代码时发现，本仓库收到带 `takeFromOtherQuestion` 的
  `Return` 后又发出一帧 `Return`（`capnp-rs/capnp-rpc/src/connection.rs:740-746`），
  而 `rpc.capnp` 的规定是接收方就地取用自己那个 answer 的结果。这条没有运行验证。

## 8. 测试与验收总表

| 要验证的性质 | 手段 | 从哪个阶段起 |
|---|---|---|
| wire 兼容、功能不退化 | 上游全部测试 | 一 |
| 与上游逐字节一致 | 差分测试（对 `capnp-upstream`）；再加一个差分 fuzz target，沿用上游 `capnp/fuzz` 三个 target 的做法 | 一 |
| 外部实现能互通 | `capnp` CLI 解码；C++ 互通脚本 | 一 |
| 没有内存错误 | miri（上游 job 的全部组合） | 一 |
| API 等于上游加一个参数 | 四个示例和 `capnpc/test/test.rs` 的 diff 存档 | 二 |
| reader 线程安全 | `Send + Sync` 静态断言 | 二 |
| RPC 功能不退化 | 上游 63 个 RPC 测试，在单线程 `LocalPool` 上保持确定性 | 三 |
| RPC 句柄线程安全 | `Send + Sync` 静态断言 | 三 |
| RPC 没有死锁和竞态 | 多线程执行器上的压力测试，带截止时间；锁顺序检查器 | 三 |
| 契约不被悄悄破坏 | CI 的 `safety-contract` job | 分阶段收紧 |
| 性能 | `benchmark` 三个用例，RPC 往返 | 零起记录，每阶段对比 |

## 9. 风险登记

| 风险 | 影响 | 应对 |
|---|---|---|
| 阶段一性能退化 | 要不要继续做后面两个阶段 | 4.6；数字出来再决定 |
| 阶段三的锁顺序和锁内调用 | 死锁，而且只在多线程下出现 | 6.4 的四条规则；6.6 的检查器和多线程测试 |
| 阶段三之后 `rpc.rs` 与上游差异很大 | 以后合并上游修复的成本高 | 选多线程的长期代价，接受它 |
| 上游在改造期间继续演进 | 合并冲突变多 | 基线固定；每个阶段结束合并一次上游 |

## 10. 规模

按要改的量和行数计，不按日历估。

| 阶段 | 要改的量 |
|---|---|
| 一 | 重写或移植约 4700 行（`layout.rs` 4044 + `arena.rs` 623）；生成器一个函数；约 20 个测试、基准和示例文件 |
| 二 | 手写调用点约 310 处，测试和示例约 170 处，生成器的读访问器部分，全部生成码重新生成 |
| 三 | 非测试的 borrow 187 处（另有单元测试 29 处），31 种 cell，6 处 `Cell` 读写；其中 57 处要逐个看，6.4 第 3 条列出的约 25 处要手工重排；测试网络加多线程 |

## 11. 待定事项

1. **crate 的发布名和版本号。** 仓库内先沿用上游的名字，发布前再定。
2. **复制型 setter 的 budget 怎么给（A2）。** 计划里按显式参数写。另一种做法是内部用默认预算，
   签名完全不变，代价是每次复制各有一份额度，不再和调用方的预算共享。
3. **server 方法要不要在线程池上并行执行。** 本计划不含。要做得给 `RpcSystem` 加一个
   执行器无关的 `Spawn` 参数，把 server 方法的 future 派出去，完成后再通知连接的任务；
   它改变任务集合的语义，应该在阶段三稳定之后单独立项。
4. **capnp-rs 的归宿。** 计划里按「迁移测试后归档」写。

## 附录 A：写侧签名不变的验证（实验）

一个 60 行的模型（2026-12-05 做，不在仓库里）：arena 是一段字节切片，句柄带
`(segment_id, word)`，按上游的签名实现了 `reborrow(&mut self) -> PointerBuilder<'_>`、
`is_null(&self)`、`clear(&mut self)`、消费式的 `get_pointer_field(self) -> PointerBuilder<'a>`、
交出 `&'a mut [u8]` 的 `init_data(self, size) -> &'a mut [u8]`，以及生成码里 setter 的调用模式
`self.builder.reborrow().get_pointer_field().init_data(size)`。
在 `-D unsafe_code` 下编译并运行通过。

关键的两行：

```rust
fn segment_mut(&mut self, id: u32) -> &mut [u8];   // 上游是 (*mut u8, u32)

pub fn init_data(self, size: u32) -> &'a mut [u8] {
    let PointerBuilder { arena, segment_id, word } = self;   // arena: &'a mut dyn BuilderArena
    let body = arena.allocate(segment_id, words)?;           // 顺序借一次
    let bytes = arena.segment_mut(segment_id);               // 整个 arena 引用在这里用完
    &mut bytes[body * 8..][..size as usize]                  // 所以能交出 'a 生命周期
}
```

同一个工具链上还验证了：`std::sync::MutexGuard` 是 `!Send`，future 跨 `.await` 持有它时
rustc 报 `future is not Send as this value is used across an await`；clippy 的
`await_holding_lock` 对同一段代码报 `this MutexGuard is held across an await point`。

## 附录 B：上游 RPC 审计摘要

来源：对 `capnp-rpc/src` 的只读审计，读源码得出。下列位置里已抽查 7 处，与描述相符：
`rpc.rs:3172-3222`、`rpc.rs:586-596`、`rpc.rs:1228-1250`、`local.rs:474-492`、
`task_set.rs:176-190`、`lib.rs:120-133`。

### B.1 `ConnectionState` 的 11 个 cell（`rpc.rs:452-476`）

`bootstrap_cap` 是普通的 `Box<dyn ClientHook>`，其余每个字段一个 `RefCell`：
`exports`、`questions`、`answers`、`imports`、`exports_by_cap`、`embargoes`、`tasks`、
`connection`、`disconnect_fulfiller`、`disconnect_promise`、`client_downcast_map`。

### B.2 其余 20 种 cell

| 所在类型 | 文件 |
|---|---|
| `QuestionRef`、`Option<Rc<ConnectionState>>`（`RpcSystem` 的连接槽）、`PipelineState`、`ImportClient`、`PipelineClient`、`PromiseClient`、`Option<Box<dyn FlowController>>` | `rpc.rs`（连接槽也在 `lib.rs`） |
| `local::ClientState`、local `PipelineInner` | `local.rs` |
| queued `PipelineInner`、queued `ClientInner` | `queued.rs` |
| reconnect `ClientInner` | `reconnect.rs` |
| `FixedWindowFlowControllerInner` | `flow_control.rs` |
| `SenderQueue` 的 `Inner` | `sender_queue.rs` |
| `split` 的一对值 | `split.rs` |
| `TaskSet` 的 reaper | `task_set.rs` |
| `ConnectionInner`、读端的 `Option<T>` 槽 | `twoparty.rs` |

### B.3 锁内有 crate 之外的代码或 drop 的 57 处

`rpc.rs` 的 35 处。「用户」表示用户实现的代码在锁内运行。

| 行 | cell | 锁内运行的东西 |
|---|---|---|
| 213 | `questions` | 贯穿 217 的 `connection` 块 |
| 217 | `connection` | `QuestionRef::drop`：`new_outgoing_message`、`get_body`、`send`（用户） |
| 510 | `connection` | `new_outgoing_message()`（用户）；被 736、792、1432、1448、2589、3037 调用 |
| 570 | `imports` | 贯穿 574 |
| 574 | PromiseClient | `resolve()`：`get_brand`、`add_ref`、旧 `cap` 的 drop |
| 679 | `connection` | `bootstrap()` 里的三个 transport 调用（用户） |
| 706 | `connection` | `message_loop`：`receive_incoming_message()`（用户） |
| 814 | `answers` | `handle_bootstrap`：`release_exports`、`bootstrap_cap.clone()`、`send()`（用户） |
| 835 | `answers` | `handle_finish`：移出 `Answer` 并 drop、`release_exports` |
| 885 | `imports` | 贯穿 890 |
| 890 | PromiseClient | `resolve()` 的 embargo 分支：transport 调用（用户） |
| 924 | `connection` | disembargo 应答任务：`get_ptr`、`write_target`、transport 调用（用户） |
| 1107 | `questions` | 处理 `Return`：`receive_caps`、`send_unimplemented`（用户） |
| 1217 | `answers` | 移出 `Answer` 并 drop |
| 1231 | `exports` | `release_export`：`get_ptr`、`exports.erase()` 里的 drop（用户） |
| 1270 | `exports`（共享） | 导出 hook 的 `add_ref` |
| 1281 | `answers`（共享） | pipeline 的 `add_ref` |
| 1334 | `client_downcast_map`（共享） | `get_ptr` |
| 1368 | `exports` | `resolve_exported_promise`：`get_ptr`、hook 的替换和 drop、`when_more_resolved` |
| 1376 | `exports_by_cap` | 嵌套在 1368 里，`get_ptr` 在加锁之后求值 |
| 1399 | `exports_by_cap` | 同上 |
| 1645 | `exports` | 导出 hook 的 `add_ref` |
| 1656 | `answers`（共享） | `get_pipelined_cap` |
| 1707 | 连接槽（共享） | `Disconnector::disconnect`：整段 `disconnect()`（用户） |
| 2017 | `flow_controller` | `FlowController::send()`（用户） |
| 2019 | `connection` | `new_stream()`（用户）、`add_task` |
| 2263 | PromiseClient | `resolve()` |
| 2350 | `PipelineState`（共享） | `ResponseHook::get()` 即用户的 `get_body`，然后 `get_pipelined_cap` |
| 2451 | `connection` | `ensure_initialized`：`new_outgoing_message`、`get_body`（用户） |
| 2671 | `connection` | `from_results_inner` 取消分支：transport 调用（用户） |
| 2721 | `connection` | `from_results_inner` 错误分支：transport 调用（用户） |
| 2895 | `connection` | `ImportClient::drop`：transport 调用（用户） |
| 3198 | PromiseClient（共享） | `write_target` 的 Promise 分支 |
| 3236 | PromiseClient（共享） | `write_descriptor` 的 Promise 分支：`add_ref` 和递归 |
| 3348 | PromiseClient（共享） | `get_resolved` 里的 `add_ref` |

其他文件的 22 处：

| 文件 | 行 | 锁内运行的东西 |
|---|---|---|
| `flow_control.rs` | 83 | `message.send()`（用户） |
| `lib.rs` | 359 | 旧连接状态的 drop（无害） |
| `reconnect.rs` | 108、118、141 | 用户的 `connect()` 闭包、`add_ref`、旧 target 的 drop |
| `local.rs` | 343、606 | `ResultsDoneHook::get()` 加 `add_ref`；`Server::as_ptr()` |
| `task_set.rs` | 99、182、183 | 旧 reaper 的 drop；`task_succeeded`；`task_failed`（用户） |
| `sender_queue.rs` | 68 | 等待项的 drop |
| `queued.rs` | 59、67、142、163、212、218、221、222、278、321、328 | redirect hook 的调用和 `add_ref`、promise 与 hook 的 drop；212 处有用户的 `ClientHook::call()` |

### B.4 嵌套借用的 36 对

外层持有期间再借内层。括号里是行号，「共享」表示 `.borrow()`。

| # | 外层 | 内层 |
|---|---|---|
| P1 | `questions`（213） | `connection`（217） |
| P2 | `questions` 共享（538） | `QuestionRef`（541） |
| P3 | `imports`（570） | PromiseClient（574），`connection` 共享（3018） |
| P4 | `exports`（1231） | `exports_by_cap`（1246） |
| P5 | `exports`（1368） | `exports_by_cap`（1376、1399） |
| P6 | `exports`（1511） | `tasks`（653） |
| P7 | `questions`（1107） | `imports`（1560、1577），client cell（1575、2931、3121），`client_downcast_map`（3138） |
| P8 | `questions`（1107） | `exports`（1645） |
| P9 | `questions`（1107） | `answers` 共享（1656） |
| P10 | `questions`（1107） | `QuestionRef`（1130、1135、1150） |
| P11 | `questions`（1107） | `answers`（1144），`QuestionRef`（1150） |
| P12 | `questions`（1107） | `connection`（510，经 1138、1141） |
| P13 | `answers`（814） | `exports`（1231），`exports_by_cap`（1246） |
| P14 | `answers`（835） | `exports`（1231），`exports_by_cap`（1246） |
| P15 | `answers`（1089） | `tasks`（653） |
| P16 | `imports`（885） | PromiseClient（890），再往下是 `connection`、`embargoes`、`client_downcast_map`、第二个 PromiseClient、queued `ClientInner`、`tasks` |
| P17 | `connection`（924） | `client_downcast_map` 共享（3162）；Import（3174）、Pipeline（3179-3185）、Promise（3196、3198） |
| P18 | `client_downcast_map`（3138） | client cell 共享（`get_ptr`） |
| P19 | `client_downcast_map` 共享（1334） | client cell 共享 |
| P20 | `imports`（3097） | client cell 共享（3101） |
| P21 | PromiseClient 共享（3198） | `client_downcast_map` 共享（3162），以及 `write_target` 递归到的其他 client cell |
| P22 | PromiseClient 共享（3236） | `connection` 共享、`exports_by_cap`、`exports`、`tasks`、`client_downcast_map`、其他 client cell |
| P23 | PipelineClient 共享（3179、3214） | `QuestionRef` 共享（3180、3215），以及同一 cell 的重复共享借用 |
| P24 | `flow_controller`（2017） | `connection`（2019），`tasks`（653） |
| P25 | `flow_controller`（2017） | flow controller 内部（`flow_control.rs:83`、`125`），再往下是用户的 `send` |
| P26 | `PipelineState` 共享（2251） | `promise_clients_to_resolve` 队列（2252） |
| P27 | `PipelineState` 共享（2350） | 同上（2368） |
| P28 | queued `PipelineInner`（`queued.rs:59`） | queued `ClientInner`（206），再往下是 redirect hook 的 `call` |
| P29 | queued `PipelineInner` 共享（163） | redirect 的 `PipelineHook`：`PipelineState`（2350）或 local `PipelineInner`（`local.rs:343`） |
| P30 | queued `PipelineInner` 共享（168） | 新 client 的 queued `ClientInner`（246、247） |
| P31 | queued `ClientInner` 共享（278） | redirect 的 `ClientHook::call` |
| P32 | `TaskSet` 的 reaper（`task_set.rs:183`） | 经 `task_failed` 到 `ConnectionState` 的每个 cell，或 flow controller 内部 |
| P33 | 连接槽 共享（`lib.rs:349`） | 新状态的 `tasks`（502） |
| P34 | 连接槽 共享（`rpc.rs:1707`） | `disconnect()` 链，`disconnect_promise` 共享（1712） |
| P35 | `ConnectionInner`（`twoparty.rs:175`） | 读端槽（177） |
| P36 | 队列 `Inner`（`sender_queue.rs:68`） | 无，只有 drop |

### B.5 `Cell` 的 6 处

`received_finish: Rc<Cell<bool>>`，在 `Answer::new` 创建（`rpc.rs:273`）。写：`845`（`handle_finish`）、
`2696`（`noFinishNeeded`）。读：`1223`（`answer_has_sent_return`，决定移不移除 answer）、
`2662`（`from_results_inner`，决定发取消的 `Return` 还是真正的 `Return`）。
两个读都是先查后做，今天靠 `handle_finish` 和结果发送之间的单线程顺序保证安全。

## 附录 C：本仓库 RPC 的经验（出处都在 `capnp-rs/` 下）

- **共享状态加锁的结构走得通。** 本仓库的 RPC 就是这种结构，9 个锁字段、约 39 处加锁
  （`capnp-rpc/src/connection.rs:60-72`、`tables.rs`）。
- **不同时持两把锁。** `capnp-rpc/src/tasks.rs:88-90` 的注释说明了理由。上游有 36 对嵌套，
  fork 做不到这条，所以改用「全局顺序加检查器」（6.4 第 2 条）。
- **等待者先登记，帧后入队。** `capnp-rpc/src/connection.rs:423-425`。
- **唤醒在锁外。** 锁内取出 waker，放开锁再 `wake()`：`connection.rs:1395-1410`。
- **一次唤醒取走全部帧，先注册再排空。** `PLAN.md:2326-2341` 记录了丢帧和丢通知两个 bug。
- **每个 async 测试带截止时间，并跑在多线程运行时上。** `PLAN.md:1514-1518`。
- **`handle` 保持同步。** `clippy::unused_async = "deny"`（`Cargo.toml:43-49`）。
