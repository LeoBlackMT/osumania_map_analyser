# 特定时间点谱面分析（graph-section-analysis）

> 目标：AI（LLM）｜语言：中文
> 本文描述「图表选区分析」功能：双击难度图表进入选区模式，拖出时间区间，把 `.osu` 文本按区间切片后重新喂给分析管线，让卡片指标刷新成该区间的结果。
> 文中 `path:line symbol` 为编写时快照，行号会漂移；定位以符号名为准。

## 1. 功能与范围

- **仅桌面壳**：入口是 `js/app/graph/section.js` 的 `initGraphSection()`，内部用 `isShellRuntime()`（`js/app/feedback/feedbackSpec.js`）判定「24061 端口 **或** 壳追加的 `#mma-shell`」。浏览器 / OBS 模式下函数直接返回：不挂监听、不改 DOM、保留全文（`rememberFullChartText` / `notifySectionAnalysis` 也各自早退）。
- **图表始终显示全谱波形**：区间跑批只刷新卡片指标，**不重画图表**（详见 §5.3）。
- **不改分析管线语义**：`runAnalysisPipeline` 签名/输出不变，区间能力完全由「输入文本被切片」实现。
- **不改缓存键、不新增设置项**：没有 `settings.json` 条目，也没有 `clearResultCache()` 变更。

## 2. 交互

| 动作 | 行为 |
|---|---|
| 双击任一图表（`.star-graph-wrap` / `.body-graph-wrap`） | `idle → armed`：两个图表容器加 `graph-section-armed`（呼吸描边 + crosshair） |
| 待命态拖拽（左键按下 → 移动 → 松开） | 实时画遮罩；松开派发 `scheduleRecompute("graph section", lazy 200ms)` |
| 待命态再次拖拽 | 直接覆盖上一次选区，不退出待命态 |
| 纯点击（无位移） | 还原上一次选区，不跑分析 |
| 再次双击 | 退出；若存在选区则派发一次全谱重算 |
| 换图（身份变化）/ 清卡 / 进入游玩 / 进入结算屏 / **图表被清空** | 复位选区（见 §8） |

**进入守卫**（`canArm`）：`isShellRuntime()`、非游玩态（`state.isInPlayState` / `malodyPlaying` / `malody4Playing`）、非结算屏（`state.clientStateName === "resultscreen"`）、`state.graphSeries` 可用（跨度 > 1ms）、至少一个图表视图可见。

**`clearSection(reason, { recompute })`**：未 armed 且无选区时为**纯 no-op**（返回 false），避免「页面启动就在结算屏」「平时进游玩态」白跑分析。

## 3. 时间轴与坐标映射

三条时间轴，不可混用：

| 轴 | 定义 | 出现位置 |
|---|---|---|
| 显示轴 | `原始时间 / speedRate` | `state.graphSeries`、`rework.graph.times`、`state.songTimeMs/songStartMs` |
| 物理轴（谱面轴） | `.osu` 文件毫秒 | 切片器、`[TimingPoints]`、`[HitObjects]` |
| 真实播放轴 | = 显示轴（DT/HT 已折算） | 状态行时间胶囊 |

**像素 → viewBox**：`js/app/graph/math.js clientXToViewBoxX()`。两图 `preserveAspectRatio` 不同（header=`none` 拉伸、body=`xMidYMid meet` 可能左右留黑边），所以按 `getBoundingClientRect` + viewBox + PAR 解算；用比例而非 `getScreenCTM`，CSS `zoom` 的缩放因子在比值里自然抵消。

**viewBox → 绘图带比例**：`u = clamp01((xVb - GRAPH_PADDING_X) / (GRAPH_VIEWBOX_WIDTH - 2 * GRAPH_PADDING_X))`，`GRAPH_PADDING_X = 6`、有效宽度 248。用户拖到图表边框附近也会被钳到绘图带两端（消除「边框与绘图区之间的间隙」）。

**选区数据**：`{ u0, u1, startMs, endMs, rateAtSelection }`。
- `u0/u1` 用于画遮罩（与设备像素、缩放、速率无关）。
- `startMs/endMs` 是**物理毫秒**，切片唯一真值来源：`物理 = 显示 × speedRate`。
- 速率变化时全谱曲线整体等比缩放、像素形状不变 ⇒ `u` 不变；物理时间与速率无关 ⇒ 切片区间不变；胶囊按 `物理 / 当前速率` 现算。

## 4. 切片器（`js/parser/osuTimeSlice.js`）

纯函数、零依赖、Node 可测：`sliceOsuTextByTimeRange(rawText, startMs, endMs) → { text, objectCount, timingPointCount }`。

| 段 | 处理 |
|---|---|
| `[General]` `[Editor]` `[Metadata]` `[Difficulty]` `[Colours]` | 原样保留（`Mode/CircleSize/OverallDifficulty` 一变，键数/OD 全歪） |
| `[Events]` | 非 Break 行原样；Break 仅保留与区间相交者（原样，不裁剪） |
| `[TimingPoints]` | 区间内全部（红/绿都留）+ 区间前最后一条红线（BPM 基准）+ 区间前最后一条绿线（SV 状态延续）；文件没有红线 ≤ start 时补**首条红线**（osu 语义：首红线向前生效）；按时间稳定升序 |
| `[HitObjects]` | `objStart <= endMs && objEnd >= startMs`（LN 用 `type & 128` 与第 6 段 `结束时间:...`）；**LN 完整保留、不截头不截尾** |
| 未知段 | 原样保留（前向兼容） |
| 换行 | `split(/\r?\n/)` → `join("\n")`，末尾补 `\n` |
| 空区间 | 结构完整、`objectCount=0`，不抛异常（由管线自然报错） |

**为什么保留原始时间戳**：所有估算器只吃相对差值；平移会引入 `canonicalizeOsuTiming`（Roxy）之外的二次偏移风险。

**为什么补前导绿线**：`sunnyWindowAlgorithm.js parseTimingsAndDetectSV()` 用绿线累计「非 1.0x 速度持续时长」判 `isSV`；区间开始正处于 SV 段内时，缺前一条绿线会丢失 `inSV` 起点。

### 4.1 四类数据源的速率口径（自查表）

图表 `times` 与 `songTimeMs` 同域，恒等式 `物理 = 显示 × rate` 对四个源都成立：

| 源 | `state.speedRate` 来源 | 图表 times | 选区换算 |
|---|---|---|---|
| osu!stable（tosu / 壳原生内存） | `modData.js`：DT/NC=1.5、HT/DC=0.75，其余 1（`desktop/src/osu/keys.rs` 同规则） | `原始时间 / rate` | `× rate` |
| osu!lazer | `modData.js`：优先 `settings.speed_change`（含自定义 Rate），否则同 stable 的 DT/NC/HT/DC 规则 | 同上 | 同上 |
| Etterna | Lua 桥 `currentRate()` → 壳 `modData.speedRate` | 同上 | 同上 |
| Malody V（选曲桥） | 桥 `speed_rate` → 壳 `modData.speedRate`；`state.analysisRate` 在桥帧里与它同值 | 同上 | 同上 |
| Malody 4.3.7 | 进程外读 `ModFlags.speed_rate` → 壳 `modData.speedRate` | 同上 | 同上 |

补充事实：
- 管线输入用 `state.analysisRate ?? state.speedRate`；`analysisRate` 只在 Malody 选曲桥帧被写且等于 `speedRate`，因此四个源的图表倍速与 `state.speedRate` 一致。
- 转换器（sm/ssc/mc → osu）**只烘焙 STOPS/DELAYS，不烘焙倍率**，切片拿到的仍是 1.0× 谱面时间。
- **选区存物理毫秒**，所以速率变化时切片区间不变；图表由 `graph.js syncGraphSeriesRate()` 用 `graphSeriesSource` 等比重画（像素形状不变），游标/暂停标记立刻回到新时间轴；胶囊按 `物理 / 新速率` 更新。

## 5. 分析管线接线（`analysis.js`）

### 5.1 全谱原文缓存

- `rememberFullChartText(rawText, contentKey, metaKey, bodyHash)`：**只在非区间跑批**（或区间/LaneAcc 补抓命中时）写入 `contentKey → { text, metaKey, bodyHash }` 的 LRU（最多 4 张，`js/app/graph/section.js`）。浏览器模式早退，不占内存；`meta:` 降级键不写入（标题键碰撞风险）。
- `getFullChartText(contentKey, metaKey)` / `getFullChartHash(contentKey, metaKey)`：按请求开始时快照的 contentKey 取全文文本与原始字节 MD5；metaKey 不一致或取不到返回 `null` / `""`。contentKey 是 `hash > 目录限定 path > id > meta`，不是可变的 `state.lastBeatmapIdentity`。
- 为什么按 contentKey 存多张：换图后再切回来时结果缓存命中、那一轮**拿不到原文**（`rawText=null`），只留一张会让选区稳定触发 `text-missing`。metaKey 校验防止错误的原文记录被另一张图复用。
- `clearResultCache()` / 关闭结果缓存 / 清卡时同一路径调用 `clearFullChartTexts()`，原文 LRU 不再跨缓存清空存活。
- 兜底：区间跑批未命中且当前是 osu 源时，直接抓一次 `/files/beatmap/file` 再切片并回填缓存；外部源没有可重抓端点，取不到时提示 `text-missing` 并复位。

### 5.2 拦截点（H1–H12）

`const sectionRange = getSectionRange(); const isSectionRun = Boolean(sectionRange);` 只在 `fetchBeatmapFile` 顶部求值一次。

| # | 位置 | 行为 |
|---|---|---|
| H1 | 入口 | 快照选区 |
| H2 | 缓存读取 | 区间不读（短路在 `state.enableResultCache` 之前） |
| H3 | 图表加载态 | 区间**跳过** `setGraphLoading`（保留曲线与 `graphSeriesSource`）；曲线已为空时 `clearSection("graph-missing")` 后 return |
| H4 | 文本获取 + `pendingSource*` | 外部源从当前桥帧取转换后的全谱，osu 从 `getFullChartText(contentKey, metaKey)` 取原文；**不消费** `pendingSourceRequestId/Active`；取不到 ⇒ `clearSection("text-missing")` 后 return |
| H5 | 文本获取后 | 非区间才 `rememberFullChartText(rawText, contentKey, metaKey, rawBodyHash)`；取到的文本与 `bodyHash` 先过 `beatmapTextMatchesFrame` 内容校验 |
| H6 | 进管线前 | `rawText = sliceOsuTextByTimeRange(...).text`（唯一输入变换） |
| H7 | `needComputed.graph` | 区间为 `false`（不产图） |
| H8 | 渲染段 | 区间不调用 `renderDiffGraph` / `clearDiffGraph` |
| H9 | 写缓存 | 区间不写 |
| H10 | `feedbackContext` / 遥测 | 区间都不写/不构造 payload |
| H11 | `if (rework)` 末尾 | `notifySectionAnalysis()` 刷新遮罩主题色与胶囊 |
| H12 | 两处 `resetReworkDisplay()` | 传 `{ keepGraph: isSectionRun }`，失败时保留全谱曲线/暂停标记/反馈上下文 |

### 5.3 图表为什么不能重画

图表要一直显示全谱波形（用户需要全局视野，选区只是叠加遮罩）。`renderDiffGraph` 会把 `state.graphSeries` 替换成传入序列；若把区间结果画上去，x 轴窗口、进度游标、暂停标记都会按「区间形状」错位。因此区间跑批同时做三件事：`withGraph=false`（不白算）、跳过加载态、跳过渲染。

## 6. 严格门控（缓存 / 遥测 / 反馈）

区间跑批是**临时派生计算**，六条硬规则：

1. 不读缓存（连 `state.enableResultCache` 都不读）；
2. 不写缓存（不 `resultCache.put`、不改变 generation、不清缓存）；
3. 不上报遥测（不构造 payload、不调用 `trackTelemetryAnalyze`）；
4. 不写 `state.feedbackContext`（成功失败都不写，保留上一轮全谱值）；
5. 不消费 `pendingSourceRequestId` ⇒ 不产生壳 result 帧；
6. 失败路径也不清空图表、不显示 "Graph unavailable"。

对应实现点见 §5.2 的 H2/H4/H9/H10/H12。

## 7. DOM 与样式

- 状态行时间胶囊：`index.html` `#section-time`（`.title-icon` 右侧），文本 `mm:ss - mm:ss`（不设上限，75 分钟显示 `75:03`），样式在 `styles/status.css .section-time`。
- 遮罩图层：两个 SVG 内各一组 `<g class="graph-section-overlay is-hidden">`（`rect.graph-section-mask` + 两条 `line.graph-section-edge-*`），位于暂停标记之后、游标之前；显隐用 **class**（SVG 上单写 `hidden` 不可靠）。
- 颜色：`--graph-section-accent` = **当前卡片主题色** `--ma-accent`，再经 `display.js ensureContrastColor(raw, "#0d1220", 3)` 提亮到在深色图表背景上可辨（高星/深色封面不再看不清）；遮罩 `fill-opacity: .22`，边界线 2.0。
- 呼吸描边：`.star-graph-wrap.graph-section-armed` / `.body-graph-wrap.graph-section-armed`——1px 边框改主题色 + 2px 外环 `box-shadow` + `outline` 1px（offset 2），`graph-section-breathe` 1.8s 呼吸；`prefers-reduced-motion` 下关闭动画。

## 8. 生命周期

| 事件 | 位置 | 处理 |
|---|---|---|
| 换歌/换难度/换外部源 | `socketHandlers.applyBeatmapState`（身份变化） | `clearSection("beatmap", { recompute: false })`（随后自己的 recompute 生效） |
| 外部源 song 帧身份变化 | `sources/externalSource.handleSongFrame` | 同上 |
| 进入游玩 | `socketHandlers.applySignalState`（`enteredPlayState`） | `clearSection("play", { recompute: true })` |
| Malody 桥 / Malody 4 进入游玩 | `externalSource.handleSongFrame`（`screen=playing/play`） | `clearSection("play", { recompute: false })`（该帧自带跑批） |
| 进入结算屏（历史成绩，`resultsFromPlay=false`） | `socketHandlers.applySignalState`（`nextIsResultScreen` 首次为真） | `clearSection("results", { recompute: true })` |
| 进入结算屏（play/replay 刚结束） | 同上 | `clearSection("results", { recompute: false })`：冻结本局 mod，不重算 |
| 清卡 | `analysis.js invokeCardClear` | `clearSection("card-clear", { recompute: false })` |
| 图表被清空 | `graph.js clearDiffGraph` / `showDiffGraphError` → `setGraphClearedHandler` | `clearSection("graph-cleared", { recompute: false })`（否则会留下「空白图 + 遮罩」的幽灵选区） |
| 新曲线渲染且身份/时间轴变化 | `graph/index.js renderDiffGraph` → `setGraphRenderedHandler` | `clearSection("graph-axis", { recompute: false })`（换图后旧 armed 态不能带进新坐标系，否则双击会被当成「再次双击退出」） |

> 身份比较由 `js/app/core/beatmapIdentity.js` 的 `isSameBeatmapIdentityFrames` 负责：两边都有 `id:` 时 id 必须相同，hash 或可比元数据冲突即换图；弱帧（缺 hash/path）由 `mergeBeatmapIdentityFrames` 补齐，不会每个包都判成换图。只有完全没有稳定段时才退回 meta/整串比较。tosu/原生部分包可能缺 `path:` 或 `hash:`，字符串变了但不是换图，不能复位选区。
> 仅改 mod（含 DT/HT/自定义速率）**不复位**：选区按物理时间保存，速率变化要保留选区并按新速率重算。

## 9. 已知限制

1. **区间独立重算**：结果是「这段谱面单独拿出来算」，不是「全谱中这段的难度贡献」；看数值时要理解这一点（遮罩 + 胶囊只提示范围，不改变语义）。
2. **SV 图**：`parseTimingsAndDetectSV` 需要 >1 个 SV 区间且 >2000ms 才判 `isSV`；超短区间可能判否，LN 子评分口径略偏。切片器已补前导绿线覆盖多数情况。
3. **跨界 LN 完整保留**：区间 LN% 会高于全谱（真实语义），模式标签可能从 RC 变 Mix/LN。
4. **原文 LRU 只有 4 张**：在超过 4 张图之间来回后，早先那张图的原文会被淘汰；osu 源会自动重抓，外部源（Etterna / Malody）只能复位并等下一次 song 帧。
5. **速率切换的 200ms 竞态**：拖拽瞬间若 mod 速率刚好变化，物理时间可能按旧速率折算一次；下一次分析/重拖会校正。
6. **空选区**：不设最小秒数/最小 Note 门槛，空结果走现有错误链路（状态行红字 / No data），不额外提示。

## 10. 验收要点

- 双击两图均能进入；一侧拖拽另一侧同步；边界贴合绘图带两端。
- 松开后指标全量刷新，图表仍是全谱形状；胶囊时间与拖拽位置一致。
- DT 开启时胶囊时间按 1.5× 折算、遮罩不动、星数按 DT 重算。
- 换图/换难度/清卡/游玩/结算五类事件均复位。
- 浏览器模式（无 `#mma-shell`）双击无反应、无监听。
- 区间跑批：无缓存读写、无遥测、无 result 帧、`feedbackContext` 不变。
