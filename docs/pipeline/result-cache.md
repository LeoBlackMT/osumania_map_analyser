# docs/pipeline/result-cache.md — 结果缓存（LRU）

> 面向 AI 的管线技术文档。文中所有 `path:line symbol` 引用均相对本仓库根目录（插件文件夹名为 `ManiaMapAnalyser by Leo_Black`，含空格，路径引用必须精确）。文中 path:line 行号为编写时快照，代码演进后可能漂移；定位源码请以符号名（symbol）为准，必要时用 grep 复核。
> 相关文档：[settings-pipeline.md](settings-pipeline.md)（设置管线，含失效触发）、[analysis-pipeline.md](analysis-pipeline.md)（分析管线总览）、[guides/cache-invalidation.md](../guides/cache-invalidation.md)（决策指南：新设置该不该加入失效——本文是"怎么工作的"，那篇是"该不该加"）。

## 1. 定位与数据流位置

结果缓存位于 `analysis.js:377 fetchBeatmapFile(reason)` 内部，是**获取谱面文件之前**的拦截层（`analysis.js:447-502`）：

```
fetchBeatmapFile() → 查缓存（analysis.js:492-502）
  → 命中：跳过 fetch/parse/估算，直接用快照渲染（analysis.js:524-526、:726-744）
  → miss：fetch .osu → 解析 → Worker/主线程估算 → 写门（analysis.js:1088-1091）→ put（analysis.js:1096）
```

- 命中时**完全跳过网络 fetch**（`analysis.js:524` cached 分支没有 fetch 调用），只做 `setEffectiveContentBarForMap` 等显示侧处理。
- 缓存只影响显示速度，**不影响计算结果**（命中快照与重算结果同源，见 §10）。
- 模块本体 `resultCache.js` 是纯模块：无 import、无 DOM（`resultCache.js:4` 头注释），Node benchmark runner 的 `smoke-result-cache.mjs` 直接加载它。

## 2. API 与 LRU 机制

`resultCache.js:15 createResultCache({ maxSize = 200 } = {})` 返回一个闭包对象，内部用 `Map` 实现 LRU：

| 方法 | 位置 | 语义 |
| --- | --- | --- |
| `get(key)` | resultCache.js:30-32 | `touch(key)` 命中则 `deepClone(map.get(key))` 返回，未命中返回 `undefined` |
| `put(key, value, {skip})` | resultCache.js:34-43 | 见 §3（skip）与下方驱逐逻辑；`deepClone(value)` 后存入 |
| `has(key)` | resultCache.js:45-47 | **同样 touch**——存在即提升为最近使用（注意：`has` 也有副作用） |
| `clear()` | resultCache.js:49-52 | `map.clear()` 且 `generation += 1`（代数 +1，见 §4/§7） |
| `get size` | resultCache.js:54-56 | 当前条目数 |
| `get generation` | resultCache.js:58-60 | 当前代数（每次 clear 递增） |

**LRU 语义**（关键）：`Map` 的插入序即最近使用序（`resultCache.js:16` 注释 "insertion order = recency order (oldest first)"）：

- **touch 提升**（`resultCache.js:19-27`）：`get`/`has` 命中时 `map.delete(key)` 再 `map.set(key, value)`，把该条目移到迭代序末尾（最新）。
- **put 驱逐**（`resultCache.js:36-41`）：key 已存在 → 先 delete 再 set（刷新位置，不占新容量）；key 不存在且 `map.size >= maxSize` → `map.delete(map.keys().next().value)` 驱逐迭代序第一个（最久未用），再 set 新条目。
- **get 与 put 均 deepClone**（`resultCache.js:6-13 deepClone`）：优先 `structuredClone`，不可用时回退 `JSON.parse(JSON.stringify(value))`（Node <17 兼容，`resultCache.js:10-11` ponytail 注释）。因此**值必须 JSON-safe**——不能含函数、Date、带方法的对象（cluster 对象见 §7 的 jsonSafe 处理）。

## 3. put({skip:true})

`resultCache.js:35`：`if (skip) return;`——**不写入、不占容量、不触发驱逐**，直接返回。

用于 meta 降级 identity（§8）：`analysis.js:1122` `resultCache.put(cacheKey, {...}, { skip: isMetaDegraded })`。这类快照"只读不写"，永远不进缓存。

## 4. 单例与工具函数

`resultCache.js` 模块级导出三个符号，供 settings.js 与 analysis.js 操作**同一个**实例：

- `resultCache.js:66 resultCache`——`createResultCache()` 默认参数（maxSize 200）的单例。
- `resultCache.js:68 clearResultCache()`——`resultCache.clear()` 的封装。settings.js 失效列表（§9）和缓存关闭时（§11）都调它；每次调用代数 +1。
- `resultCache.js:72 resultCacheGeneration()`——返回当前代数。analysis.js 在**分析开始时**捕获（`analysis.js:400 genAtStart`），写门前比对（§7）。

调用方不持有实例、只持有这层工具函数，从而保证设置失效与分析读写作用于同一缓存。

## 5. 缓存键

`analysis.js:489`：

```js
const CACHE_KEY_STAR_UNIFIED_VERSION = "star-v16"; // 请求作用域 contentKey（版本沿革见下）
const cacheKey = `${CACHE_KEY_STAR_UNIFIED_VERSION}|${state.estimatorAlgorithm}|${requestContentKey}|${requestModSignature}`;
```

版本前缀 + 三段含义：

| 段 | 来源 | 说明 |
| --- | --- | --- |
| `star-v16` | 常量 `CACHE_KEY_STAR_UNIFIED_VERSION`（analysis.js） | 缓存语义版本。v3 前：星数统一为 Sunny 原始 sr（Azusa/Roxy/Mixed/XDC1 的 star 被归一化，见 difficulty-estimation.md §显示星数）后旧快照失效；**v4（2.1.0 修复）：转换器难度别名修复（Etterna 桥 `Difficulty_*` 前缀此前匹配失败 → 恒取 .sm 首块）使同 identity 的旧快照（错误首块结果）必须作废**；v5：Mixed 低难 RC 段 Azusa⊕Companella 融合 + Azusa LN 门控；**v6：Roxy 的 `graph` 时间轴还原为原始谱面时间（此前是被 `canonicalizeOsuTiming` 平移过的分析文本时间轴，见 roxy_algorithm.md），旧快照的 `times` 会让图表 x 轴窗口与进度线整体错位**；**v7：Etterna junk 文件（技能值全零）不再显示 `0.00`——快照里 `ettResult` 的语义变化，旧快照没有 `junkFile` 字段，命中后会静默退回 `0.00`（见 [breakings/2026-09-20](../breakings/2026-09-20-ett-ux-and-companella-capsule.md)）**；**v8：Roxy meta 头对退化修正项 `corr_lowCj` 改用「特征关闭状态取值」截断（`\|z\| <= \|mean/scale\|`）——该系数是在特征恒为常数处拟合的（beta/scale = -134），遇到正常触发值即外推出极端离群项，单张图实测被压低 2.49 分，见 roxy_algorithm.md §11.1**；**v9：4K LN 后修正（lnCorrection——Companella 输出之后 +0.5 门控修正）+ 新估算器 Polaris——Mixed 在 4K LN 主导图上的 numeric/estDiff 语义变化，旧快照必须失效**；**v10：Mixed 进 Polaris 两层——(a) 4K 的 LN 半标签改由 Polaris 的 4K LN 曲线校准（建计划前替换 lnDifficulty）；(b) 7K 的整条路线改走 Polaris（L5 与 RC 早退都指向它，RC/LN 两半与 numeric 全部校准，胶囊由 Sunny 变 Polaris）；另 Companella RC 偏移由常数改为层级依赖（level 两段 + 斜坡）——Mixed 在 4K/7K 上的 estDiff 与 numeric 语义都变了，旧快照会显示未校准的标签与旧偏移，必须失效**；**v11：Companella 后修正收敛为低段Only——偏移只在 level < 2.5 施加 +0.19（斜坡与高段 +0.804 移除，实机测试否决）、4K LN 后修正（lnCorrection）整体移除——4K Companella 路由谱面的 numeric/estDiff 会比旧快照偏低，必须失效**；**v12：4K 算法侧全部回退、Polaris 收敛为 7K 专用——Companella 偏移整体移除（低段 +0.19 也撤销，实机复测仍见高段受影响）、Polaris 的 4K LN 曲线删除（4K 选 Polaris 回退 Sunny、Mixed 的 4K LN 半回到 Sunny 表原值）——4K 的 numeric/estDiff 回到无修正基线，必须失效**；**v13：修复 `sunnyCore.computeXbar` 的 `crossMatrix`（重构时误用另一套矩阵，Sunny/Mixed 星数与 estDiff 漂移）——所有以 Sunny 为基线的结果语义恢复，旧快照必须失效**；**v14：缓存键从可变 identity 改为请求作用域的 contentKey（hash > 目录限定 path > id > meta），快照新增 contentKey/metaKey 并在命中时校验——修复“请求期间切图时端点返回另一张图，整份快照被写到当前图键下”的错误结果，旧键必须失效**；**v15：Mixed 4K RC 树接入 `Roxy+XDC1` 对称融合与双向 `≥0.50` 切 `XDC1`、低难 C8'（`≥0.50` 切 `XDC1`）及高段 `XDC1+Azusa` 对称融合——Mixed 在 4K RC 谱面上的 `estDiff` / `numericDifficulty` / `actualEstimatorAlgorithm` 语义变化，旧快照必须失效**；**v16：全卡 RD / MR 列变换支持——主分析（所有估算器、Pattern、Ett、Interlude、Graph、PP、6K）在进入算法前统一执行 RD/MR 置换，选歌→Play 按真实 seed 重算整卡，modSignature 扩为 7 段——RD/MR 谱面旧快照（未置换结果）全部作废，必须失效** |
| `estimatorAlgorithm` | `state.estimatorAlgorithm`（appContext.js:179） | 用户选择的算法。注意不是实际算法——Azusa 回退 Sunny 时 key 仍含 "Azusa"，快照内用 `actualEstimatorAlgorithm` 记录实况（§10） |
| `lastBeatmapIdentity` → `requestContentKey` | `state.lastBeatmapIdentityInfo.contentKey`（analysis.js 请求开始时快照） | 请求作用域的内容键：`hash:${md5}` > `path:${folder/filename}` > `id:${id}` > `meta:${artist::title::version::mapper}`。**含 md5 时文件被替换（内容变化）后 hash 变、键变，天然免疫文件替换**；缺 hash 时用目录限定路径，避免同名 `.osu` 跨目录碰撞。用请求开始时快照而不是可变的 `state.lastBeatmapIdentity`，防止请求期间切图把另一张图的 body 写进当前键 |
| `modSignature` | `state.modSignature` | mod 签名，modData.js 构建（见下） |

**identity 构成**（`js/app/core/beatmapIdentity.js` + `socketHandlers.js applyBeatmapState`）：`createBeatmapIdentityFrame()` 把 id/hash/path/meta 分开保存，再拼展示用 `identity`（`id:${id}` / `hash:${md5}` / `path:${folder/filename}`，三者皆无时 `meta:${artist::title::version::mapper}`）。`contentKey` 只用于缓存键/原文 LRU：hash > 目录限定 path > id > meta。弱帧（缺 hash/path）由 `mergeBeatmapIdentityFrames()` 用上一帧补齐；同 id 但 hash 或元数据冲突时判为换图（导入/替换同 id 文件的场景）。空 identity 直接 return 不触发分析。

**body 身份校验（v14+）**：`/files/beatmap/file` 供奉的是请求那一刻的当前谱面，与 WS 帧不是原子快照。`analysis.js fetchBeatmapFile` 在请求开始时快照 frame，fetch 回来后用 `readBeatmapResponse()` 对响应原始字节计算 MD5（`bodyHash`），再经 `beatmapTextMatchesFrame(osuText, frame, { bodyHash })` 校验：当 `frame.hash` 与 `bodyHash` 同为 32 位 hex MD5 时，直接以磁盘字节哈希作为权威身份校验；若缺少其一，才回退比对 `.osu [Metadata]` 的 Artist/Title/Version/Creator/BeatmapID/BeatmapSetID（Artist/Title 同时接受 Unicode 变体，忽略 `BeatmapID` `0`/`-1`，并在文本字段无冲突且 `Title`、`Version` 均匹配时容忍 `.osu` 中陈旧的 `BeatmapID`/`BeatmapSetID`）。不一致就丢弃本次 body 并做最多 3 次有限重试（不 remember 原文、不渲染、不写缓存）；重试耗尽后抛出加载错误退出加载态，避免状态栏永远卡死。这是“整张卡片显示另一张图”与“正式 Ranked 图旧 ID 卡加载”的共同修复点。

**modSignature 构成**（`modData.js`）：

```js
const modSignature = [
    Number(speedRate).toFixed(5),      // 倍速，5 位小数
    odFlag == null ? "none" : String(odFlag),
    cvtFlag == null ? "none" : String(cvtFlag),
    classic ? "1" : "0",               // Classic 感知星数标志（第 4 段）
    randomSeed == null ? "none" : String(randomSeed), // RD 随机种子（第 5 段）
    randomEngine,                      // RD 引擎（none / stable / lazer，第 6 段）
    mirror ? "1" : "0",                // MR 镜像标志（第 7 段）
].join("|");
```

即 `speedRate|odFlag|cvtFlag|classic|randomSeed|randomEngine|mirror`（共 7 段），只含**计算相关维度**（`modData.js`：避免 lazer mod payload 无关字段波动导致重算抖动）。第 4 段 `classic` 由 `modData.js` 判定（`client === "lazer" ? modCodes.has("CL") : !modCodes.has("SV2")`，详见 mod-handling.md §2）——classic 切换会改变星数密度，必须进键。第 5~7 段纳入 RD 种子、RD 引擎（stable 与 lazer 置换逻辑不同，引擎隔离防止互相误命中）与 MR 镜像标志。返回对象同时含 `modSignature` 字段与 `modCodes`、`classic`、`randomSeed`，由 `modData.js getModData(data, {...})` 计算。

## 6. 命中判定：覆盖检查

查缓存的前提（`analysis.js`）：`state.enableResultCache && requestContentKey`。随后 `resultCache.get(cacheKey)`，取到快照后先做**内容身份校验**，再做**覆盖检查**：

```js
snapshot.contentKey === requestContentKey
&& snapshot.contentVerified === true
&& (!requestMetaKey || snapshot.metaKey === requestMetaKey)
&& snapshot.computed.graph === needComputed.graph
&& snapshot.computed.pattern === needComputed.pattern
&& snapshot.computed.ett === needComputed.ett
&& snapshot.computed.interlude === needComputed.interlude
&& snapshot.computed.pp === needComputed.pp
```

**七项**全匹配才命中，任一不匹配视为 miss 走完整重算。前三项是 v14 新增：即使缓存键碰撞或快照来自旧语义，身份/内容不符也拒绝复用。

- `needComputed` 是**本次分析需要哪些计算产物**的布尔集（`analysis.js:452-474`）：pattern（键型）、ett（Etterna MSD）、graph（难度图）、interlude（Interlude 星数）、pp（ReworkPP 谱面侧指标，`contentBarShows("ReworkPP")`，`analysis.js:473`）。各项由当前显示需求与算法需求推导（如 `state.diffText === "Graph" || contentBarShows("Graph")` 需要 graph，`analysis.js:468`；Companella/Mixed 需要 ett 与 interlude，`analysis.js:459`、:469-472）。
- `snapshot.computed` 在写入时保存：`analysis.js:1121` `computed: needComputed`。
- **显示类设置（contentBar/srText/diffText 切换等）由覆盖检查处理，而不是缓存失效**——改了显示需求但没改计算需求时仍可命中（如从"显示难度"切到"显示 MSD"若 needComputed 不变）；改了计算需求（如切到 ReworkPP 主体，`needComputed.pp` 由 false 变 true）则检查自动判 miss 重算。
- `needComputed` 用 fetch 前的保守值（`analysis.js:449-451` 注释：尚未经过谱面级 `effectiveContentBar` override），仅用于覆盖检查；实际 shows*/need* 在执行块内 override 之后重新计算。

## 7. 写门

`analysis.js`，全部条件同时满足才 `resultCache.put`：

```js
if (!cached && state.enableResultCache && requestContentKey
    && contentVerified
    && errors.length === 0
    && rework && !isStaleRequest()
    && genAtStart === resultCacheGeneration()) {
```

| 条件 | 含义 |
| --- | --- |
| `!cached` | 必须是 miss（命中的快照本来就在缓存里，无需再写） |
| `state.enableResultCache` | 开关开启 |
| `requestContentKey` | 请求开始时快照的内容键存在（否则连键都不完整） |
| `contentVerified` | body 已通过响应字节 MD5 或元数据比对（或外部源注入文本被视为可信）。未验证的 body 即使 contentKey 是 hash 也不写缓存 |
| `errors.length === 0` | 分析全程无错误（`errors` 数组定义于请求开头） |
| `rework` | 估算结果真实存在 |
| `!isStaleRequest()` | 请求未过期：`requestSeq` 或 `analysisEpoch` 任一变化即过期——**换图/换 mod 会立即让在途请求失效，不必等下一次 fetch 开始** |
| `genAtStart === resultCacheGeneration()` | **代数守卫**：期间 settings.js 调了 `clearResultCache()` 则拒绝写回 |

写入内容：`contentKey`/`metaKey`/`contentVerified`（v14 新增的身份校验字段）、`rework`（star/estDiff/numericDifficulty/numericDifficultyHint/graph/lnRatio/columnCount/lnStar/typePercentageData）、`patternReport`、`mergedClusters`、`ettResult`、`interludeStar`、`isVibroMap`、`sixKConst`、`actualEstimatorAlgorithm`、`parsedInfo`、`ppMetrics`、`laneAccText`、`computed: needComputed`。

**jsonSafe 包装**（`analysis.js:1092-1095`）：clustering.js 的 cluster 对象带 `format()`/`Importance` 方法，`structuredClone` 无法拷贝（违反 resultCache 的 JSON-safe 契约），故 `mergedClusters` 等经 `jsonSafe(value) = value == null ? value : JSON.parse(JSON.stringify(value))`（`analysis.js:1095`）只存渲染所需普通字段。

## 8. meta 降级（永不写入缓存）

当 tosu 缺少 beatmap id/hash/path 时，identity 降级为标题元数据（`socketHandlers.js:263-266`）：

```js
const hasMetadataIdentity = beatmapTitleKey.replace(/[:]/g, "").length > 0;
if (identityParts.length === 0 && hasMetadataIdentity) {
    identityParts.push(`meta:${beatmapTitleKey}`);
}
```

处理链：

1. `analysis.js` 开头 `isMetaDegraded = requestContentKey.startsWith("meta:")`——由请求作用域的 contentKey 判定。
2. 查询侧：只要 contentKey 存在就会尝试查缓存（`meta:` 键也可能命中——但如果从未写入过，实际永远 miss）。
3. 写入侧：`resultCache.put(..., { skip: isMetaDegraded })` → `put({skip:true})`（§3），**meta 降级快照永不进入缓存**。

原因：meta 键只含标题，**碰撞风险**（同标题不同谱面共用一键）；且 md5 缺失意味着无法检测文件替换。因此 meta 身份下的分析结果只读不写，缓存对该类谱面实际上不生效。

## 9. 失效列表（settings.js `SETTING_CACHE_KEYS`）

settings.js 的命令监听回调在**任何计算相关设置变化**时调 `clearResultCache()`（`settings.js:870-874`，遍历 `SETTING_HANDLERS` 并过滤 `SETTING_CACHE_KEYS` 集合）。完整 13 个键（`settings.js:787-793`）：

| # | 设置键 | 对应设置 |
| --- | --- | --- |
| 1 | `estimatorAlgorithm` | estimatorAlgorithm |
| 2 | `azusaSunnyReferenceHo` | azusaSunnyReferenceHo |
| 3 | `etternaVersion` | etternaVersion |
| 4 | `companellaEtternaVersion` | companellaEtternaVersion |
| 5 | `useSvDetection` | useSvDetection |
| 6 | `VibroDetection` | VibroDetection（uniqueID 大写 V，state 字段小写 `state.vibroDetection`） |
| 7 | `wsEndpoint` | wsEndpoint（仅在 `changed` 不在 `recomputeNeeded`，故显式列出——`settings.js:864-869` 注释） |
| 8 | `forceSunnyWindow` | forceSunnyWindow |
| 9 | `enableLNDifficulty` | enableLNDifficulty |
| 10 | `enableAnalyzeLN` | enableAnalyzeLN |
| 11 | `enableAlwaysShowLNDifficulty` | enableAlwaysShowLNDifficulty |
| 12 | `extendedEstimationRange` | extendedEstimationRange |
| 13 | `gameClient` | gameClient（数据源切换会改变可用字段与 identity 语义，故进失效列表，见 §多数据源补充） |

**已移出失效列表的显示派生设置**（toggle-diff 实证零输出契约差异，30 样本子集）：

- `debugUseAmount`——命中时重放排序 + Category 覆盖（§10）。
- `display6kLevel`——命中时按缓存 star 重算 sixKConst（§10）。

两者**仍保留在 `SETTING_RECOMPUTE_KEYS`**（settings.js:776-784）：设置变化仍会触发一次调度重算，但重算走**缓存命中分支**（不 fetch、不跑 pipeline），只做命中恢复 + 重派生 + 重新渲染——这就是显示更新机制。`enableAlwaysShowLNDifficulty` **不能**移出（toggle-diff 显示 estDiff 在 lnRatio<0.15 谱面上有真实差异——它改变了计算产出的 estDiff 字符串）。

**规则**：

- 新增**计算影响**设置必须加入 `SETTING_CACHE_KEYS`——缓存键不含它（§5），漏加会静默提供过期结果。
- 纯**显示**设置**不得**加入——覆盖检查（§6）已处理；若该设置改变的是"写时快照内的显示派生值"，则需要 §10 的命中重派生而不是失效（否则白丢命中）。
- **不要与关闭清除混淆**：`settings.js:699-701` 是 `applyEnableResultCacheSetting`（`settings.js:693`）内"缓存从开启切到关闭时清一次缓存"，语义是停用前清理残留；`SETTING_CACHE_KEYS` 才是运行期失效集合。前者是设置本身的副作用（settings-pipeline.md §8），后者是任何计算设置变化的统一失效点。

## 10. 命中恢复（actualEstimatorAlgorithm + 显示派生重算）

命中时快照直接恢复全部结果（`analysis.js:726-744` cached 分支）：

- `analysis.js:728` `state.actualEstimatorAlgorithm = cached.actualEstimatorAlgorithm`——**从快照恢复，绝不重算**。Azusa/Roxy 因谱面被拒而回退 Sunny 的判定结果存在快照里（写入侧 `analysis.js:1115` `actualEstimatorAlgorithm: state.actualEstimatorAlgorithm`），命中时直接还原。
- 其余恢复项：`rework`（:727）、`resolvedEstDiff`/`resolvedNumericDifficulty`/`resolvedNumericDifficultyHint`（:730-732）、`lnStar`/`state.lnStar`（:742-743）、`typePercentageData`（:744）。

**命中重派生**（task 13）：快照内有两个字段是"写时刻的显示派生值"——`sixKConst` 与 `mergedClusters`——它们依赖写时刻的 `display6kLevel`/`debugUseAmount`。这两个设置已移出失效列表（§9），命中时必须按当前设置重派生：

- **sixKConst**（`analysis.js:733-741`）：不再直接取 `cached.sixKConst`，而是按 `runAnalysisPipeline` §6 同公式从缓存数据重算——`state.display6kLevel && columnCount === 6 && star 有限且 > 0` 时 `Math.round((star * 200 / 81 + 7 / 6) * 100) / 100`，否则 `null`。公式与 pipeline 逐字一致（6K 下 rework.star 恒为 Sunny sr），已验证与 pipeline 输出位级相同；4K 恒 null。这样"写时开→命中时关"置 null、"写时关→命中时开"按 star 补算。
- **mergedClusters + debugUseAmount 后处理**（`analysis.js:842-873`）：缓存里的 `mergedClusters` 是写时刻（可能已排序/覆盖过 Category 的）结果。命中时从 `cached.patternReport?.Clusters`（与 miss 路径同一原始来源）重放 `mergeDuplicateClusters`（display.js 纯数据字段，JSON-safe），再对**当前** `debugUseAmount` 重放 `applyDebugUseAmountPostProcess(clusters, report)`（按 Amount 降序排序 + 用首位 cluster 的 SpecificTypes[0]/Pattern 覆盖 `patternReport.Category`）——hit/miss 共用同一辅助函数。

读展示层时始终用 `state.actualEstimatorAlgorithm`（用户选择仍留在 `state.estimatorAlgorithm`）。

## 11. 注意事项

- **缓存键不含** `display6kLevel`、`extendedEstimationRange`、`forceSunnyWindow`、etterna 版本、debug 标志等——正确性完全依赖 §9 的失效列表 + §10 的命中重派生。任何新计算影响设置漏加失效 = 静默过期结果；任何"显示派生值进了快照"的新设置，要么加失效、要么按 §10 模式实现命中重派生（toggle-diff 实证差异再决定）。
- **关闭清除**：`enableResultCache` 从开切关时立即 `clearResultCache()`（`settings.js:699-701`），防残留快照在重新开启后命中旧数据。
- **JSON-safe 契约**：get 与 put 双向 deepClone（§2），值含函数/Date/带方法对象会炸——cluster 等必须走 jsonSafe 剥壳（`analysis.js:1095`）。
- **deepClone 成本**：每次 get/put 各克隆一次，命中快照较大时（含 graph 数据）有开销；这是"只读快照、防外部篡改"的取舍。
- **`has()` 也有 touch 副作用**（§2）：任何命中检查都会改变 LRU 顺序。
- **meta 降级谱面缓存不生效**（§8）：性能上可接受，正确性上必须——标题键无法保证唯一。
- **generation 是失效探测器**：`clearResultCache()`（代数 +1）是唯一让写门 `genAtStart === resultCacheGeneration()` 失败的路径（§7）；调 `clear()` 手动重置场景等同理。
- **Node 环境**：`resultCache.js` 无 import，benchmark runner 的 `smoke-result-cache.mjs` 直接 `import` 它跑 8 个冒烟用例，修改本模块后建议跑一遍该用例保持 Node 侧兼容。
## 多数据源（外部源）补充

外部源（`ett:` / `mdy:` / `mdy4:` 前缀 identity，见 [../features/multi-source.md](../features/multi-source.md)）的缓存键语义：

- identity 含**内容摘要 md5**（壳对谱面原文或谱面文件字节计算）——跨包同名/跨难度不串快照；外部源 mtime 不参与键。
- 三个前缀分属**三个不同源**、互不命中：Etterna `ett:`、Malody V `mdy:`、Malody 4 `mdy4:{md5}`。`mdy4:` 的 md5 是**游戏自身的身份键**（谱面文件字节摘要），因此**免疫改名与曲名变动**：同一张谱换文件名/改曲名仍是同一个缓存条目。
- modSignature 由 externalSource **直构**，**最多 7 段**：`speedRate|odFlag|cvtFlag|classic|judge|win|pro`，不走 modData 派生、与 client 无关。第 5 段 = 判定档（`malody4` 用字母、未知 `"?"`；桥通道用 `judge{n}`），**第 6 段 = 窗口缩放因子**（仅桥通道，`win{winScale}`）、**第 7 段 = Pro**（仅桥通道，`pro0`/`pro1`/`pro?`）；非桥帧的第 6/7 段为空串，故 Lua 通道与 `malody4` / Etterna 仍是 5 段。speedRate 段 = 桥 rate 派生（真实倍率）。
- 第 5/6/7 段都是硬要求，各自对应一件**会静默出错**的事：判定档决定换算出的等效 OD；**Turbo 1.2 与 Dash 1.2 的 speedRate 相同、只能靠第 6 段区分**；**Pro 在同一判定档与同一倍率下改变等效 OD，只能靠第 7 段区分**。任一变化都必须重算——不进键就会命中旧快照，出现"旧星数配新 OD"的静默错误结果。三者都由壳随 song 帧下发（`meta.judge` / `winScale` / `pro`），变化即触发一次重发。
- `gameClient` 设置变更进入 `SETTING_CACHE_KEYS`（保守兜底）；`etternaRoot` / `malodyRoot` / `malody4Root` / `lazerStorageRoot` 不影响键值（这些根目录都是壳配置，不是插件设置）。
- meta 降级（`meta:` 开头 identity）规则对外部源不适用（外部 identity 恒含 md5 段）。

## 区间分析（section run）：不读不写

「特定时间点谱面分析」的区间跑批是临时派生计算，**完全不进结果缓存**：

- 不调用 `resultCache.get`（`analysis.js` 的 H2 守卫短路在 `state.enableResultCache` 之前，连设置项都不读）；
- 不调用 `resultCache.put`（H9），不改变 `generation`，不清空缓存；
- 退出选区后的全谱跑批仍按原缓存键命中，所以「拖一下再退出」能秒回整图口径。

原因：缓存键是 `star-v16|算法|contentKey|modSignature`，不含时间区间；写进去会让下一次整图分析命中半张谱面的快照。完整规格见 [../features/graph-section-analysis.md](../features/graph-section-analysis.md)。
