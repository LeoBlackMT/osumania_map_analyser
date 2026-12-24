# 桌面壳（desktop shell）技术文档

> 面向 AI 的技术文档（实现细节、检测逻辑、契约、构建）。**人类使用教程**见 [docs/shell-guide.md](../shell-guide.md)（安装/窗口操控/桥接线/故障排查）。多数据源整体架构见 [multi-source.md](multi-source.md)。

## 1. 定位与架构

桌面壳是可选的 Tauri v2 桌面窗口，同时是三大协作方：

1. **宿主窗口**：加载插件页——**缺省一律**落壳自身 **24061** 静态服务；只有壳配置显式 `osuTransport: "tosu"`（AV 误报排查用的逃生开关）才恢复旧策略（在线 ⇒ tosu 插件页，离线 ⇒ 24061）。为什么改：原生传输的端点下发（契约 v6 的 `sources.osu.osuTransport`）与桥都只在壳自己的页面上生效，"tosu 在线 ⇒ 主窗去 tosu 页"会让 native 传输永远不可达（DEC-21 缺陷②，`desktop/src/app/url.rs` 的 `startup_url()`）。窗口提供置顶/无边框/透明形态，可覆盖在游戏（含全屏）之上。
2. **本地聚合桥**（无 tosu 环境时的数据面）：
   - `24060` HTTP POST——Malody 编辑器分析入口（经 WS 中转到页面）；
   - `24061` HTTP——插件页静态服务（`index.html`、`presets.html`、**设置页 `settings.html`**）、`/settings`（插件设置，见 §3c）、`/shell-config`（壳配置）、`/open-settings`（打开设置窗口）、`/cover/`（封面白名单）；
   - `24061/ws` WS——帧通道（hello/state/song/settings/result/control + ping），页面与壳双向（帧契约见 §3，**本机 HTTP 面不属于该契约**，见 §3c）；
   - **`24062`**——**tosu 兼容子集 origin**（osu 原生传输的数据面：WS `/websocket/v2`、WS `/websocket/commands` 黑洞、`GET /files/beatmap/{file,background}`，全部带 `Access-Control-Allow-Origin: *`，Host 门禁只放行本机 24062），见 §3d。
3. **Etterna 数据源轮询器**：2Hz 轮询桥文件（`Save/MmaBridge.txt` / `Save/MmaGameplay.txt`），解析后广播 song/state 帧。
4. **Malody 4.3.7 只读观察器**：200ms 一拍——从进程外读锚点身份键（`ReadProcessMemory`）、tail 游戏日志取场景、轮询 `config.json` 取变速位与判定档，广播 `malody4_selection` / song / state 帧。**不向游戏目录写入任何文件**、不注入、不 hook（详见 [multi-source.md](multi-source.md) 与 [malody4-source.md](malody4-source.md)）。
5. **osu 原生读取器**（只读内存，250 ms 一拍）：当 Stable/ppy.sb 与 Lazer 或多个 osu 进程同时存在时，优先选择**前台窗口所属 PID**；同一客户端仍有多个无法区分的目标时保留 multiple-instances，不按内存大小猜。
`desktop/src/osu/**` 按**位数**分派客户端（stable = 32 位签名扫描 / lazer = 64 位偏移表驱动），L0–L3 四层门后由 `osu/packet.rs` 组装 tosu v2 形状载荷，经 24062 供页面消费。**只声明读内存 API**（`PROCESS_VM_READ | PROCESS_QUERY_INFORMATION`），不注入、不写、不挂起。完整架构/失败语义/操作手册见 [osu-native-source.md](osu-native-source.md)。

模块：`desktop/src/{main,config,frames,etterna,malodyv,settings_window}.rs` + `app/`（builder/instance/kde_overlay/lazer_launcher/profile/url/shortcuts/window_events/window_state） + `feedback/` + `malody4/{mod,anchor,library,gamelog,selection,config,model,spec,settings,runtime}` + `osu/{mod,win,scan,patterns,discovery,anchor_cache,stable,lazer/{...,linux},offsets,beatmap_file,keys,packet,model,invariants,shadow,compare}` + `server/`（mod/http/ws/post/log/bridge/**osu_compat**/**osu_source**/hit_events/replay_frames/replay_pauses） + `sys/`；契约 `desktop/docs/CONTRACT.md`（**v14**）。窗口内插件数据面还有一个**独立本机端点**：`127.0.0.1:17653` 的 `POST /selection`，由 Malody V 游戏内选曲桥（BepInEx 插件）推送（见 §3b）。

## 2. 启动流程（app 模块 + config.rs）

启动编排已从 `main.rs` 抽出（`main.rs` 现仅 16 行：`ensure_portable_profile()` → `try_forward_and_exit()` → `app::run()`），实际逻辑位于 `desktop/src/app/`（`builder.rs` 建窗与生命周期、`url.rs` 的 `startup_url()`、`instance.rs` 的单实例探针、`profile.rs` 的便携目录）。以下为等价流程：

```
probe_existing_instance()（24061，3×200ms 探测；命中本壳 → 原样带 --settings 则转交 POST /open-settings，
  然后一律 exit(0)（不建任何窗口）；端口被外部进程占用 → error + exit(2)）
plugin_dir() 解析（env MMA_PLUGIN_DIR 覆盖 → exe 上溯 0..=3 层找
  含 index.html 的 "ManiaMapAnalyser by Leo_Black" → 兜底相对路径）
probe_tosu_env()（exe 目录向上 ≤3 层找 tosu.env；MMA_SKIP_TOSU_PROBE 跳过）
startup_url()（desktop/src/app/url.rs；契约 v7，DEC-21 ②）：
  ├─ 壳配置 osuTransport != "tosu"（缺省 auto）→ url = http://127.0.0.1:24061/   ← 一律落壳页
  └─ 显式 "osuTransport": "tosu" → 命中且 tosu_online()（TCP connect 2s）⇒ http://{ip}:{port}/{插件目录 %20}/
                                    未命中/离线 ⇒ http://127.0.0.1:24061/
server::start（24060/24061 + 17653 桥监听 + 24062 osu 兼容 origin + osu 读取线程 + 30s 定时帧 + etterna poller）
window.navigate(url)
setup：单实例且带 --settings → settings_window::open_or_focus（主窗恢复之后）
```

目录检测（如实标注）：

- **插件目录**：`MMA_PLUGIN_DIR` 环境变量 > exe 目录逐级上溯 0–3 层，每层拼 `ManiaMapAnalyser by Leo_Black` 并校验 `index.html` 存在；都不中则用相对路径。发布形态（exe 与插件目录同层）上溯 0 层即命中；开发形态（target/debug）上溯 2 层命中仓库根。
- **tosu.env**：从 exe 所在目录开始向上（含当前层）最多 3 层；解析 `SERVER_PORT`（默认 24050）与 `SERVER_IP`（默认 127.0.0.1）；根目录 = tosu.env 所在目录（用于 `settings/{插件名}.json` 只读读取）。
- **Etterna 与 Malody V 根**：`MMA_ETTERNA_ROOT` / `MMA_MALODY_ROOT` 环境变量 > **壳配置 `mma-shell-config.json`**（exe 旁，`{gameClient, etternaRoot, malodyRoot, malody4Root, lazerStorageRoot, combinedMode, hotkeys, logLevel}`，可直接编辑，30s 周期检测变化后重载并推送 settings 帧）> tosu 在线只读。无 tosu 用户无需下载 tosu 即可配置游戏路径。启发探测（Steam 库/常见路径）带**盘符就绪预检**——不存在的盘符（用户没有 D: 盘等）快速跳过、绝不 panic/阻塞；且探测结果 30s TTL 缓存，未配置根目录时轮询器不会每个周期都打注册表与盘符。
- **Lazer 数据目录**：壳配置 `lazerStorageRoot`（或 `MMA_LAZER_STORAGE_ROOT`）显式指定**包含 `files` 目录的数据根**（通常 `%APPDATA%\osu`，不是 `osu!.exe` 的安装目录；也可直接选 `...\files`，读取器会归一到父目录）。留空时按 `storage.ini` → 默认 `%APPDATA%\osu\files` 自动探测；修改后需重启壳才重新附着读取器。默认 Lazer 安装不会生成 `storage.ini`，因此该显式选项是默认路径探测失败时的兜底。
- **Malody 4.3.7 根**：解析链顺序为「运行中的进程目录（只要求同目录有 `malody.exe`，不做版本校验，以便版本不符能如实报 `target-mismatch:*`）→ `MMA_MALODY4_ROOT` → 壳配置 `malody4Root` → tosu 设置同键 → 启发候选」。前四级一律"非空即采纳"；第五级是**唯一做版本校验**的一级，候选是**绝对路径**且仅在 PE 三重校验通过时采纳，故"留空 `malody4Root`"不等于关断（要关断请把 `MMA_MALODY4_ROOT` 指向不存在的路径）。`root-not-configured` 只表示整条链走完仍为 `None`。

## 3. 契约 v14 帧

| 帧 | 方向 | 载荷要点 |
| --- | --- | --- |
| hello | 壳→页 | `{contract: 14, tosuOnline}`；页面接受 `[3,14]`，越界=终态（页面停止重连并提示）。**壳升版而页面不升会让 `sendControl` 一起失效**（拖动把手与置顶/穿透/关闭快捷键），两处常量必须同步 |
| state | 壳→页 | tosuOnline/errors/sources{etterna{alive,playing,playingExpireAt},**malody{alive,transport,screen,playing,eventSeq,judge,pro,turbo}**,malody4{alive,playing,screen,reason?,judge?},**osu{alive,lazerLaneAccReady,osuTransport{mode,host,port,wsPath,filesPath},gate?,client?,reason?,degradedFields?,phase?,notice?,progress?}**（v6 新增，见 §3d；`lazerLaneAccReady` 自 v13 起报告 Linux lazer LaneAcc 就绪状态）} |
| song | 壳→页 | requestId/source/identity/modData{rate,cvtFlag,...}/meta{...judge?}/cover/rawText；**桥通道另带 `screen`/`judge`/`pro`/`turbo`/`cvtFlag`/`winScale`**（`cvtFlag`/`winScale` 可为 `null`＝未知，页面据此关闭动态 OD 而非假定 1.0；`cvtFlag` = Malody Holds/Taps → IN/HO） |
| malody4_selection | 壳→页 | `{path, speed_rate, screen, sequence, event, version, chart_hash, source}`；`event ∈ anchor-changed/scene-changed/heartbeat/hidden`，`path` 为空 = hidden（未选中/不可用），原因另经 `sources.malody4.reason` 与壳日志给出 |
| settings | 双向 | 设置 JSON（在线 = tosu 设置文件内容，离线 = 本地 `mma-settings.json`；壳在来源切换/文件变化/离线 POST 后主动推，设置页离线时另做 pull-on-notify，见 §3c） |
| result | 页→壳 | requestId/statusHint/errors/activeSource/star/pattern/updatedAt |
| mania_hit_events | 壳→页 | `{reset, session?, offset?, events:[{col,result,offset}]}`（v9，v14 加 `session`/`offset`；LaneAcc 逐判定，≤2048 条/帧分块；Lazer `hitEvents` / **Stable per-note judgement**） |
| mania_replay_frames | 壳→页 | `{reset, session?, offset?, frames:[{time,keys}]}`（v10，v14 加 `session`/`offset`；LaneAcc 原始按键帧，≤4096 帧/分块；Lazer `Player.Score.Replay.Frames` / **Stable `Score+0x34`**） |
| laneacc_sync | 页→壳 | `{}`（v9；页面刷新/重连取本局全量，只回当前连接，v14 起与广播共队按序发送） |
| replay_pauses | 壳→页 | `{hash, pauses, available, speedRate}`（v11；回放暂停，`hash` = 64-hex `.osr` store key，`pauses` = 物理谱面时间 ms，见 §3f） |
| replay_pauses_sync | 页→壳 | `{}`（v11；页面刷新/重连取当前回放暂停快照，只回当前连接） |
| control | 页→壳 | `{action: toggleTopmost\|toggleClickThrough\|alwaysOnTop\|clickThrough\|close\|dragStart\|resizeStart, value?: bool, direction?: Direction}`（窗口操控；`resizeStart` 为 v13 新增并要求 8 方向 `direction`；toggle 为 Wayland 页面内快捷键兜底，状态以 `mma-shell-state.json` 为权威） |
| ping | 双向 | 15s keepalive |

> **本机 HTTP 面不属于帧契约**：§3c 的 `/settings`、`/shell-config`、`/open-settings` 与静态服务是壳内的本机 HTTP 端点，没有帧型、没有 `{v, type, seq}` 信封、也不新增 `state`/`song` 字段，因此**它们自身不升契约版本**（CONTRACT.md §13）。壳的 `CONTRACT_VERSION` 与页面 `bridgeClient.js` 的同名常量**当前都是 14**——v10 的升级来自 LaneAcc 的 `mania_hit_events` / `mania_replay_frames` / `laneacc_sync`（§3e），v11 的升级来自回放暂停的 `replay_pauses` / `replay_pauses_sync`（§3f），v12 的升级来自 stable/ppysb `play.seed` / `resultsScreen.seed`，v13 的升级来自 `control.resizeStart` 与 `sources.osu.lazerLaneAccReady`，v14 的升级来自 `session`/`offset` 流有序元数据、`laneacc_sync` 与广播单通道按序发送及 `PlayerLoader` 重试隔离，页面接受区间 `[3,14]`（CONTRACT.md §10/§11.8/§20/§21）。

## 3b. Malody V 选曲桥端点（`127.0.0.1:17653`）

游戏侧是 BepInEx 6 IL2CPP 插件 `MMAMalodySelection.dll`（本仓库自建 fork，源码 `bridges/malody/bepinex/plugin/`），它 `POST /selection` 推送选曲/游玩/结算观察。壳侧实现 `server/bridge.rs`：

- **载荷 12 字段**：上游 8 字段 + `judge_level`（0..4 ↔ A~E，`MAX` 不算档位）+ `pro_judge` + `turbo` + `cvt`（Holds/Taps → IN/HO）。四个字段全部容错：缺失/`null`/类型错/越界一律视为"未知"，**绝不拒收**（旧插件仍可用）。
- **门禁顺序**：Host 白名单 → 路径沙箱（`canonicalize` 后必须落在 `{malodyRoot}/chart/` 内且后缀 `.mc`/`.osu`）→ **任何 Origin 头出现即 403** → 方法 → Content-Type → body 长度 → JSON。任一步不过都返回 JSON 错误体。
- **真实事件判定 = 内容七元组**（`path, rate_text, screen, judge_text, pro_text, turbo_text, cvt_text`）；心跳与重复观察不产生帧、不续期。`turbo`/`cvt` 必须在元组里：选曲界面切 Turbo 或 Holds/Taps 时倍率不变，少了它们会把它当成重复而静默停在上一个值。
- **`winScale`**：只有"确认非 Turbo（`turbo == false`）且倍率命中名义值 1.2/1.5/0.8（±0.005）"才给 `1/名义值`；Turbo／未知／自定义倍率一律 `null`。**未知不得与"确认非 Turbo"混为一谈**——那正好会让 Dash/Rush/Slow 被当成 Turbo。
- **判定档来源**：插件值优先；插件没给才回落 `{malodyRoot}/config.json` 的 `user_judge_level`，两者都有且不一致时用插件值并打**一条** info。Pro **永不**来自该文件。
- **端口被占**：壳报"Malody 选曲桥端口 17653 被占用，游戏内选曲跟随不可用"，其余功能不受影响。

## 3c. 本机 HTTP 端点（`127.0.0.1:24061`）

Host 头只放行 `127.0.0.1:24061` / `localhost:24061` / `[::1]:24061`（无 Host 头的裸 HTTP/1.0 客户端放行），其余 403（DNS rebinding 防护）；设置页与端点同源，故无需 CORS。唯一例外是 `/feedback`：tosu 在线时页面由 24050 提供，该端点显式允许 24050/24061 两个来源（不带 `*`）。

| 端点 | 方法 | 状态码与语义 |
| --- | --- | --- |
| `/settings` | GET | 200 + **权威链全量对象**（在线 = tosu 设置文件；离线 = `mma-settings.json`；都没有则生成默认骨架并落盘）。读取侧不设只读门控——只读体现在写侧 |
| `/settings` | POST | 200 + **合并后的全量对象**（请求键优先的读-改-写，base 的未知键保留，绝不把文件截断成请求体）；**403 `tosu online: settings are read-only`**（在线只读；判据与 GET 第 1 级是**同一个表达式**，且 POST 内先复探 tosu 存活、跳变经 `apply_tosu_online_transition` 切源）；**400**（body 不是合法 JSON 或不是对象）；**500**（base 不可读或写盘失败）。成功 → 更新缓存 + 广播 settings 帧 |
| `/shell-config` | GET | 200 + `{config, resolved:{etternaRoot,malodyRoot,malody4Root,lazerStorageRoot}, window:{topmost,clickThrough}, feedback:{replay,endpoint}}`（`config` = `mma-shell-config.json` 全文；`resolved` = **实际采纳**路径，解析不到为 JSON `null`；`feedback.endpoint` 仅在壳用 `MMA_FEEDBACK_ENDPOINT` 启动时非 null，供页面本地联调）；**400 `shell config unreadable`**（配置不可读）。**CORS**：对 24050/24061 的 loopback Origin 与 `tauri.localhost` 返回 `Access-Control-Allow-Origin`（与 `/feedback` 同白名单，不用 `*`），供 `24050#mma-shell` 初始读取 `combinedMode` |
| `/shell-config` | POST | 200 + 合并后的全量壳配置（请求键优先，未知键保留）；**400**（body 非 JSON / 非对象 / base 不可读或写盘失败——这几种情况**什么都不写**，不生成骨架）。成功 → 更新缓存 + `clear_detect_caches()`（根目录探测缓存失效）+ 广播 settings 帧 |
| `/open-settings` | POST | 200 `{}`（**异步**发起建窗/聚焦，不等窗口真的建出来）；**503 `no app handle`**（无窗口模式：app 句柄未注入） |
| `/show-main` | POST | 200 `{}`（异步取消最小化、显示并聚焦主窗；第二实例未带 `--settings` 启动时调用）；**503 `no app handle`** |
| `/offsets/status` | GET | 200 + `{status, generator_supported, generator_ready, stable, ppysb, ppysb_active, lazer}`（报告已加载或本地最新可用偏移表、来源与 revision；`lazer.bundled` 标识随包参考表） |
| `/offsets/generate` | POST | 200 + 生成器 JSON 结果（调用 `gen.exe live --json`；仅 Windows）；**400**（非 Windows 或生成失败）；**404**（未找到 `gen.exe`）；**500**（启动进程失败） |
| `/offsets/update` | POST | 200 + 远端签名清单更新结果（`status`: `ok` / `partial` / `error` / `busy` 及逐表失败原因） |
| `/feedback` | POST/OPTIONS | 200 + `{payload, auth}`：从 native 快照重算 `bid/checksum/rate/mods/hits/weight`，Ed25519 签名后交页面转发（壳不发 HTTPS）；**422** gate 失败（见 `src/feedback/mod.rs` 的原因码）；**409** 无读取器/快照；**413** body >4KB；OPTIONS 返回 204 预检头 |
| `/cover/...` | GET | 白名单内的具体文件 200（`Access-Control-Allow-Origin: *`）；未列入白名单 404 |
| `/`、`/settings.html`、`/presets.html`、`/js/**`、`/styles/**` 等 | GET/HEAD | 插件目录静态文件（`canonicalize` 防穿越，`Cache-Control: no-store`）；其他方法 405，目录穿越/不存在 404 |
| `/ws` | WS | 帧通道（§3 的八型 + diag 旁路），Origin 仅 loopback |

设置页资源（`settings.html`、`js/app/settingsPage/*.js`、`styles/settings-page.css`）全部由静态分支服务，无需为 24061 增加路由。

## 3d. osu 原生传输（24062 兼容 origin + 端点下发，契约 v6）

**动机**：壳内已能**只读**读取 osu!stable / osu!lazer（`desktop/src/osu/**`），需要一个页面零改动就能消费的数据面；页面只有**一个 host 字符串**（`js/app/core/appContext.js:getSocketHost()`，DEC-20），所以"换数据面"必须由壳**下发端点**、页面在 **socket 层**运行时切换。走设置路径会踩 `wsEndpoint ∈ SETTING_CACHE_KEYS` ⇒ 每次切换清空结果缓存，故**绝不写 `wsEndpoint`**（DEC-12）。

- **端点**：`127.0.0.1:24062` 的 tosu 兼容子集——WS `/websocket/v2`（每 150 ms 一帧）、WS `/websocket/commands`（接受握手后一帧不发，黑洞）、`GET /files/beatmap/{file,background}`；全部响应带 `Access-Control-Allow-Origin: *`（含 403/404/405/500），Host 头只放行 `127.0.0.1:24062` / `localhost:24062` / `[::1]:24062` / 无 Host 头，其余 403（`desktop/src/server/osu_compat.rs:169-202,545-611`）。
- **实时为默认**：帧来自壳内读取线程的最新载荷；`MMA_OSU_COMPAT_REPLAY=1` 回到 B1 的固定谱面回放（测试开关，`osu_compat.rs:17-24,78-82`）。**没有当前谱面 ⇒ 一帧不发 + 文件路由 404**（绝不回落到别的图）。
- **`sources.osu`**：`{alive, osuTransport{mode,host,port,wsPath,filesPath}, gate?, client?, reason?, degradedFields?, phase?, notice?, progress?}`；`alive ≡ mode == "native"`；**值变即推**（2 s 一拍检测），不等 30 s 周期帧。
- **`mode` 决策**（`desktop/src/server/osu_source.rs:83-111`）：24062 未绑定 / 壳配置强制 `tosu` ⇒ 立即 `tosu`；读取器健康 ⇒ 立即 `native`；刚掉线且此前健康过（< 25 s 抗抖动窗口）⇒ 保持 `native`（页面保留最后一张好卡片）；掉线 ≥25 s 或从未健康过 ⇒ `tosu`。
- **页面侧**（`js/app/core/appContext.js:25-98`、`js/app/sources/shellState.js:70-79`）：只有**壳页**（`location.port === "24061"`）接受覆盖，且要求 `wsPath`/`filesPath` **逐字等于** `/websocket/v2` 与 `/files/beatmap`（不符即拒绝，fail-closed 仍走 tosu）；切换只做 `socket.setHost()`（关闭曾创建过的全部 socket），**不清结果缓存**。native 位同时进路由存活回窗与 osu 败方门控（`js/app/sources/sourceManager.js:127,186`），否则原生帧会被当"败方帧"缓冲掉（换图不更新）。
- **扫描提示**：L0 附着/锚点扫描会持续 13–23 s（冷启动与游戏重启各一次），壳下发 `phase`/`notice`/`progress`，页面写进**自己的元素** `#osu-scan-hint`（`js/app/sources/osuScanHint.js`；`notice` 为空就不显示）。相位三项是**向后兼容追加**（契约版本仍 v6）。
- **字段级冻结 / 身份保持**：冻结时 WS 只发 `client`+`state`、文件路由 404；身份指针瞬态失败时（<2.5 s）改发**最后一张好图**的 `beatmap` 块、文件路由供奉同一张图（200）；`unhealthy` 一帧不发。详见 [osu-native-source.md](osu-native-source.md) §7.3。
- **完整架构、reason 闭集、健康机（L0–L3）、两本操作手册与自检清单**：见 [osu-native-source.md](osu-native-source.md)。

## 3e. LaneAcc 判定事件与原始帧（契约 v10 / v14）

- 下行 `mania_hit_events`：`{reset, session?, offset?, events:[{col,result,offset}]}`；`reset:true` = 先清空再应用（v14 起可携带各流独立代号 `session` 与块起始下标 `offset` 供去重和缺口检出）。
  - Lazer：`ScoreProcessor.hitEvents`；Stable **V1**：`gameplay+0xDC` 的 `List<Note>`（`+0x9C` 列、
    `+0x5C` judgement、`+0xA4/+0xA8` press/release、`+0xA0` hold，`offset=0`），
    **分轨/左右手用游戏自己的判定**。Stable **V2** 不用 note-list 的 `+0x5C`/`+0xA8`；
    页面从原始帧自己算每 note 头/尾。
- 下行 `mania_replay_frames`：`{reset, session?, offset?, frames:[{time,keys}]}`，来源为 Lazer `Player.Score.Replay.Frames` / Stable `Score+0x34`；
  顶部 ScoreV1 转换 + Stable V2 分轨/左右手用。
- 上行 `laneacc_sync`：页面刷新/重连时只向当前连接回放本局全量（判定事件 ≤2048 条/帧、原始帧 ≤4096 帧/块分片，首帧 reset，v14 起与广播共用单连接排队顺序发送）。
- 壳读取 `Player → ScoreProcessor.hitEvents`（`List<HitEvent>`，stride 0x40）；表 `score` 段缺失时
  不发帧。`HitEvent` 布局来自 live 实测（TimeOffset@0x10 / Result@0x18 / HitObject@0x00）。
  生成器在选歌/结算等非 play 状态不会重新测 `score` 段，但只会从**同版本**同目录旧表保留该段，避免一键生成
  把 LaneAcc 的表结构覆盖掉。新版本完整流程：先在游玩/回放生成 `score`，再在结算屏生成 `results`；跨版本旧表不参与补段。
- Lazer 仅在真实 `Player` 轮询判定与回放帧。经 `PlayerLoader` 退出时保留本局日志供结算和重连；从选曲等 `Other` 屏进入 `PlayerLoader`、从 `PlayerLoader` 重回 `Player` 或在 `Other` 切图时复位日志。`PlayerLoader` 和 `Other` 清除旧 `play.mods`。Linux x86_64 仍通过 tosu 获取谱面和时钟，壳报告 `sources.osu.lazerLaneAccReady` 并发送同样的判定事件和回放帧。
- 功能与公式见 [lane-acc.md](lane-acc.md)，协议细节见 `desktop/docs/CONTRACT.md` §16。

## 3f. 回放暂停（契约 v11）

- 下行 `replay_pauses`：`{hash, pauses, available, speedRate}`。`hash` = `ScoreInfo.<Hash>`（64-hex，
  `.osr` 的 store key）；`pauses` = **物理谱面时间** ms（`.osu` 毫秒轴）；`available:false` = 拿不到。
- 数据来源：play/回放 `Player.Score@+0x480 → Score.ScoreInfo@+0x08 → ScoreInfo.Hash@+0x40`；
  结算屏 `ResultsScreen.Score@+0x3A0 → ScoreInfo.Hash@+0x40`（2026.1005 实测；表字段
  `score.score_info` / `score.score_hash` / `results.score_hash`）。
  壳读 `<storage>\files\<h>\<hh>\<hash>`，跳过 `replayData`，`lzma-rs` 解压尾部 `scoreInfo`，取 `pauses`。
- 上行 `replay_pauses_sync`：页面在 `hello` 后/重连时发送；壳只回当前连接一条快照，无状态回空帧。
- 24062 兼容子集根字段 `replayHash`（v11 起）：页面用它校验帧属于当前回放。
- 采集线程 100 ms 轮询，同 hash 只解析一次；文件缺失/解析失败按 hash 退避 2 s 重试；离开回放约 1 s 后清空。
- 2026.921 的偏移表已移除（2026-11-11 cleanup）：该构建原生读取不可用（回落 tosu），回放暂停固定显示 `Pause Data Unavailable`。
- **版本门槛**：`pauses` 数组自 lazer `2025.724.1-tachyon` / `2025.816.0-lazer` 起才有；更早的成绩只有 `pause_count`，显示 `Pause Data Unavailable`（见 [pause-detection.md](pause-detection.md) §7.1.1）。
- 功能与页面行为见 [pause-detection.md](pause-detection.md) §7；协议细节见 `desktop/docs/CONTRACT.md` §18。

## 4. 窗口操控（v2 起）

窗口默认无边框、透明、置顶且可调整大小。用卡片上方的短把手移动窗口，用窗口边缘调整大小；页面缩放保留 WebView 的 `Ctrl+滚轮` / `Ctrl+=` / `Ctrl+-` 操作。

**KDE Wayland 后端选择**：Linux 入口 `desktop/src/main.rs` 在 GTK 初始化和线程启动前，检测 `XDG_SESSION_TYPE=wayland`、`XDG_CURRENT_DESKTOP` 含 `KDE`（冒号分隔，不区分大小写）、`DISPLAY` 非空且未设置 `GDK_BACKEND`，此时设为 `x11,wayland`，通过 XWayland 使用已有的 `start_dragging`、`set_always_on_top` 和窗口位置恢复。该路径在 `WEBKIT_DISABLE_DMABUF_RENDERER`、`WEBKIT_DMABUF_RENDERER_FORCE_SHM` 均未设置时，默认设置 `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`：用共享内存传递合成帧，避开 NVIDIA DMA-BUF 导入导致的透明窗口空白，保留 WebKit 的加速合成与 WebGL。用户显式设置上述渲染变量或 `GDK_BACKEND` 时优先采用用户配置。XWayland 无法连接时回落到原生 GTK Wayland，此时仍受该后端不支持置顶和窗口定位的限制。窗口状态格式不变。此外 `desktop/src/app/kde_overlay.rs` 会在全屏置顶启用时同步 KWin 窗口规则，并将原规则一次性备份到用户状态目录 `ManiaMapAnalyser/backup/kwinrulesrc.before-overlay`。

**页面侧窗口交互**：主窗口导航到带 `#mma-shell` 的插件页；本地 24061 页面也显示窗口把手。普通 tosu 页面保留原始布局。窗口布局由 `html.shell-window` 控制，因此 WebSocket 握手和重连不会移动卡片。

- **移动**：卡片上方有独立的 72 × 16px 把手，顶边预留 6px 缩放区。卡片向上延伸时，把手跟随卡片。桥已连接时只发送一次 `dragStart`；握手未完成、断线或发送失败时，鼠标事件交给 Tauri 的 `data-tauri-drag-region`。原生拖动权限仅授予主窗口的启动来源。
- **调整大小**：四边和四角在窗口外沿 6px 内接收鼠标输入，以契约 v13 的 `resizeStart` 发起系统缩放。卡片在可用宽度内排版，状态行、源圆点和标签保留自己的点击区域。
- **提示**：鼠标接近边缘 16px 时点亮对应边，悬停把手时显示描边。提示停留 350ms 后淡出；失焦或离开即清除。卡片缩放不会改变把手与缩放区的实际尺寸。

**全局快捷键**（tauri-plugin-global-shortcut，启动时注册，支持范围见下方平台差异）：默认 `Ctrl+Shift+T` 置顶开关、`Ctrl+Shift+C` 点击穿透开关（`set_ignore_cursor_events`）、`Ctrl+Q` 关闭；**可经 `mma-shell-config.json` 的 `hotkeys` 覆盖**（避免与系统冲突），注册成败写入日志（`shortcut FAILED` 即冲突）。**平台差异**：Windows（RegisterHotKey）/X11（XGrabKey）为真全局，失焦/穿透均生效；**KDE Wayland 下 XWayland 的 XGrabKey 无法保证在原生 Wayland 窗口获得焦点时触发**——壳窗口聚焦时由页面内默认快捷键兜底（经 control 帧 `toggleTopmost`/`toggleClickThrough`/`close`，见 §3）。窗口位置/尺寸/置顶/穿透状态持久化到 `mma-shell-state.json`（exe 旁），启动恢复、切换与关闭时保存；置顶/穿透以该文件为唯一权威（快捷键、control toggle、5s persister、窗口事件四写通道均先合并磁盘值再写，避免旧内存快照回滚对侧通道的切换）。Windows 透明白闪已由 `noRedirectionBitmap` 配置缓解（如仍有白闪属已知抖动）。

**设置窗口（`settings_window.rs`，本轮新增）**：壳内第二个普通 OS 窗口（Tauri label `settings`，标题 `ManiaMapAnalyser — Settings`，默认 1040×720、首次居中、`always_on_top(false)`），承载 24061 的 `settings.html`。三个入口共用 `settings_window::open_or_focus`：全局快捷键 `hotkeys.settings`（默认 `Ctrl+Shift+S`）、CLI `--settings`（单实例启动时在 `setup` 里打开；已有实例时转交 `POST /open-settings` 后 `exit(0)`）、`POST /open-settings`（浏览器/脚本）。`settings.html` 缺失时只记 warn 且**不置标志**（不会出现"显示已开却没有窗口"）；`build()` 失败时复位标志 + 按磁盘恢复主窗置顶并记 error（自愈）。

- **线程规则**（改这个模块前必读）：除原子标志与文件 I/O 外，**一切**窗口 API（`build`/`show`/`unminimize`/`set_focus`/`close`/`set_always_on_top`）只在 `std::thread::spawn` 的闭包内调用。原因是主线程内联派发 + wry 建 WebView2 会阻塞在 `wait_with_pump`（`send_user_message` 在主线程上是内联执行，`run_on_main_thread` 也不是解法），在主线程/回调里同步建窗会自死锁。快捷键、HTTP、`on_window_event` 回调只碰原子标志与文件。
- **几何**：写入 `mma-shell-state.json` 的 `settings` 嵌套字段（`SettingsWindowState`），并向前兼容读取遗留的独立文件 `mma-shell-settings-window.json`。`Moved`/`Resized` 载荷是 **physical** 像素，恢复用 `PhysicalPosition`/`PhysicalSize`（builder 的 `position`/`inner_size` 是 logical，混用会在高 DPI 下逐次漂移）。
- **置顶与事件分流**：窗口打开期间临时 `set_always_on_top(false)` 主窗（**不写** `mma-shell-state.json`；关闭或建窗失败时按该文件恢复），两个全局快捷键回调（置顶/穿透）在 `is_open()` 时只记 debug 并 return，避免把设置窗口盖住。`on_window_event` 按 `window.label()` 分流：`main` = 原逻辑 + `CloseRequested` 连带 `settings_window::close()`（关 overlay 一起关设置窗口）；`settings` = 几何写入 `mma-shell-state.json` 的 `settings` 字段，`CloseRequested`/`Destroyed` 复位标志并恢复主窗置顶。
- **已知差异（计划 §11-Q9）**：置顶/穿透的**页面内兜底路径**（Wayland 无全局快捷键时页面经 control 帧 `toggleTopmost`/`toggleClickThrough` → `server/ws.rs handle_control`）**没有** `is_open()` 门控——设置窗口打开期间按这两个兜底键仍会切换置顶并写 `mma-shell-state.json`，主窗可能重新盖住设置窗口。本轮刻意保留该差异（保持"不动 `ws.rs`"）；修法是 4 行（让 `handle_control` 也走 `is_open()` 判定），另立处理。

**设置页（`settings.html`）的页面侧事实**（导航顺序 **Shell → Card Settings → Presets**，表单段标题即 "Card Settings"，指叠加卡片自身的设置）：

- **表单由 `settings.json` schema 生成**：`js/app/settingsPage/settingsForm.js` 在运行时按 `settings.json` 的 `entries` 逐项渲染（`header` → 分组标题；`checkbox`/`options`/`text`/`color` → 对应控件；默认值取条目的 `value`），且只渲染 `presets/schema.js loadSettingsSchema()` 找得到 `apply{Key}Setting` applier 的键；`preset`/`presetStorage` 刻意排除（预设库归预设区的完整管理器）。**新增设置不需要改设置页**：改 `settings.json`（tosu UI 定义 + 默认值）并按 AGENTS.md 同步 `config.js` `defaults` 与解析/应用函数即可，页面自动跟随。
- **Links 行（页面顶部）**：`settings.json` 的 `button` 条目中**壳内可达的 4 个**（`GuideButton` / `PresetGuideButton` / `IssueButton` / `BenchmarkButton`）不在表单里，由 `js/app/settingsPage/settingsLinks.js` 渲染进 `settings.html` 顶部的 `#settings-links-root`（状态栏下方、导航栏上方，打开窗口第一眼可见）；另两个（`PresetButton` / `DebugButton`）指向 tosu 自己提供的 `http://localhost:24050/ManiaMapAnalyser.by.Leo_Black/…`，在壳里并不存在，由该模块的 `EXCLUDED_LINK_IDS` 排除（**不改 `settings.json`**——tosu 设置界面照旧渲染全部 6 个）。`PresetButton` 的主机端口改写逻辑保留在 `settingsPage/index.js buttonUrl()`：tosu 在线时的只读提示仍经 `presetsPageUrl()` 取该条目拼 tosu 预设页地址，预设管理入口没有丢失。
- **链接行为**：设置页 Links 行与预设区 `Guide` 按钮（`presets/manager.js`）共用 `js/app/externalLink.js openExternalLink()`——先 `window.open(url, "_blank", "noopener")`；返回空（Tauri/WebView2 拦下）则复制到剪贴板并提示 `Link copied — open it in your browser.`。两处点击都 `preventDefault()`，设置窗口自身绝不导航走。预设区 Guide 在壳窗口里以前是死按钮。
- **hotkeys / combinedMode 补缺**：`config.rs::ensure_shell_config()` 对**已存在**的 `mma-shell-config.json` 只补不改——`hotkeys` 缺失/非对象，或四个键（`topmost`/`clickThrough`/`close`/`settings`）中某个缺失、空串时，按 `DEFAULT_HOTKEYS` 补齐并落盘（复用 `write_exe_json` 的 tmp + rename 写者），用户写过的值原样保留；`combinedMode` 缺失/非对象/非法 `enabled`/空或非法 `modules` 时补默认四模块（至少一个）。无改动不落盘。因此 Shell 面板的「Open settings window」总有值，组合模式也有合法初始值。快捷键仍只在启动时注册，改后需重启。
- **组合模式编辑区**：Shell Configuration 面板（位于“内存偏移表管理”区块之后）的 `combinedMode` 行提供总开关、五个模块复选框（键型 / Etterna技能组 / 曲线 / PP / 分轨准确度）与上/下移动按钮；写入整对象 `{enabled, modules}`（数组顺序即卡片显示顺序）。最后一个已勾选模块的复选框禁用，保证至少一个；不进 tosu 设置，但可随预设保存（预设快照的 shell 专属键，浏览器导入时自动剥离，详见 [content-bar-tabs.md](content-bar-tabs.md) §5.1）。

## 4b. 配置、日志与路径容错

- **壳配置 `mma-shell-config.json`**（exe 旁，首启自动生成骨架）：`gameClient`/`etternaRoot`/`malodyRoot`/`malody4Root`/`lazerStorageRoot`/`combinedMode`/`hotkeys`/`logLevel`；损坏或非法字段自动回落默认并警告（不崩溃）。`malody4Root` 由桥安装器的第三个游戏项（`Malody 4`）自动写入——该选项**只写这个键、不复制任何文件**，卸载只清该键。
- **全量插件设置 `mma-settings.json`**（exe 旁）：**权威链只有一个判据——tosu 是否在线**（`config::resolve_plugin_settings`）：① tosu 在线（`shared.tosu.is_some()` 且 `tosu_online`）→ tosu 设置文件权威（只读；离线**绝不**读该文件，即使它存在）；② 否则读本地 `mma-settings.json`；③ 本地也没有 → 按插件 `settings.json` 的 `value` 生成默认骨架并落盘（`ensure_plugin_settings` 只在**离线且本地无文件**时播种，不继承 tosu `values.json` 里的旧值）。`GET /settings` 按此链返回；离线 `POST /settings` 走 `merge_plugin_settings` 读-改-写（请求键优先、未知键保留）并广播全量；定时器对本地文件的检测带 `if !online` 门控（`stat → read → stat` 防读到写一半的内容），对 tosu 文件的检测带 `if online` 门控。
- **图形化设置界面**：设置窗口（§4）运行 24061 上的 `settings.html`——在线只读（表单禁用 + `POST /settings` 403 + 预设区换成 tosu Presets 页面链接），离线可写（改一项即 POST → 落盘 + 广播 overlay；预设区为完整管理器，自定义预设写进 `mma-settings.json` 的 `presetStorage`，离线不显示 LastSavedPreset 行）。页面侧经预设 transport 注入（`setPresetTransport`，见 [presets.md](presets.md)「离线（壳）模式」）。
- **路径容错**：根路径字段经 `normalize_path` 归一化——`\` 与 `/` 混用、尾部斜杠均处理（用户写 `D:\Games\Etterna` 或 `D:/Games/Etterna` 均可；JSON 内单反斜杠是非法转义，文档已提示用 `/` 或 `\\`）。
- **日志**：`mma-shell-{YYYYMMDD}.log`（exe 旁 `logs/` 目录）按日轮转、保留 7 个，每行 `[YYYY-MM-DD HH:MM:SS] [级别] 消息`；`log_level()` 按 `mma-shell-config.json logLevel` 过滤（debug/info/warn/error/off）。逐帧/轮询/诊断日志为 debug 级（info 只留启动/错误/快捷键注册）。

## 5. 构建与发布

- 开发：`cargo build`（debug 保留控制台输出）。
- 发布：`cargo build --release`；打包脚本 `release.ps1`（Windows，打 zip）/ `desktop/build-linux.sh`（Linux，打 tar.gz，保留执行位），版本号均读插件 `metadata.txt`，产物落在仓库 `release/{timestamp}-{version}/`（包含带壳完整包与纯插件本体包；**两个平台的带壳包目录结构相同**：插件内容在包根、`mma-shell`/`mma-shell.exe` 与 `index.html` 同级，另有 `bridges/` 与 `offsets/`）；**Windows release 为 GUI 子系统**（`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`）——正式交付无命令行窗口。
- **入包规则（两个脚本同一份）**：开发产物一律不入包——`bridges/` 下的 `.tools`（NuGet 包缓存约 97 MB）、`bin`、`obj`、`tests` 按目录名排除；`bridges/malody/bepinex/plugin/` 只发安装素材 `MMAMalodySelection.dll` + `LICENSE` + `NOTICES.md`（安装器只读 DLL，后两者是该 DLL 的 MIT 归属与来源说明），5 个 `.cs`、`.csproj`、`NuGet.Config`、`build.ps1` 都是开发文件。两个脚本随后都断言加载器 `bepinex-il2cpp-788.zip`、`unity-libs/2022.3.62.zip` 与插件 DLL 在包内（前两者是 gitignore 的本地资产，缺一即装不上）。
- **平台**：Windows 全功能；Linux 支持 Etterna 数据源（0.75+ 官方 Linux 版），也可接入通过 Steam/Proton 运行的 Malody V，壳将桥上报的 Windows 盘符经该游戏 Proton 前缀解析为 Linux 路径，再执行 `chart/` 目录校验。Malody V 自动桥和编辑器通道只分析 `.mc`/`.osu`；`.sm`/`.ssc` 由 Etterna 源处理。x86_64 Linux 上可通过 `--launch-lazer` / `./run-lazer.sh` 采集 osu!lazer LaneAcc。**Malody 4.3.7 源仍仅 Windows**（`ReadProcessMemory` 与 PE 版本校验为 Win32 语义）：Linux 上该源以 `platform-unsupported` 不可用，不影响其余源与浏览器模式。
- CI：`.github/workflows/shell-build.yml`——仅当 **main 分支 `desktop/**` 变更**时构建 **Windows + Linux**（release 产物上传 artifact `mma-shell-windows` / `mma-shell-linux`；Linux = ubuntu-24.04 + Tauri 系统依赖）；`workflow_dispatch` 可手动触发。Linux 构建曾因无受众移除，Etterna 0.75 发布官方 Linux 版后恢复（Ubuntu 24.04 VM 全链路实测）。

## 6. 已知限制与待办

离线设置持久化已实现（`mma-shell-config.json` 壳配置 + `mma-settings.json` 插件设置 + 页面 `/settings` 应用，在线时仍以 tosu 为准只读）；本轮新增**图形化设置窗口**（§4）与三个本机端点（§3c），离线可写、在线只读，权威链收敛为"在线 tosu / 离线本地"。壳配置（Shell Configuration）面板直接提供置顶（Always on Top）与点击穿透（Click-Through）开关及特征表生成（Live Generator）与更新控件。**已知限制**：置顶/穿透的页面内兜底路径不经 `is_open()` 门控（§4 末的 §11-Q9 差异）；第二实例遇到不带 `/open-settings` 的旧壳时静默退出并记日志；`mma-shell-state.json` 既有的并发写隐患未处理（超出本轮范围）；Wayland 无全局快捷键（设置窗口用 `--settings` 或浏览器直开兜底）；离线且本地无 `mma-settings.json` 时骨架取插件默认值，**不继承** tosu `values.json` 里的旧值。外部源封面消费（壳 cover URL 已下发）为待办。真机验证项：Etterna 主题桥真实写入、Malody 编辑器文件通道（WriteFile `<base>_mma_request.json` → 壳扫 chart/（两级目录 mtime 快筛，≤1Hz）→ 谱面 = 同目录 `<base>.mc|.osu` → 分析 → 卡片展示，处理完删 request；DoRequest POST 实测被 Malody 网络层拒绝（invalid url: {body}），故不走网络通道）、PlayMeta 字段、Malody 4.3.7 真机端到端跟随；窗口穿透与透明目视。浏览器模式（无壳）不受影响：osu! 单源，control/result no-op。来源指示器：空心=无源；osu! 粉 / Etterna 紫 / Malody 4 亮青（`#22d3ee`）/ Malody V 蓝实心——**Malody 4 = Malody 4.3.7 原生客户端，与 Malody V 是两个独立源、两个独立圆点颜色**。

**壳检测不到 tosu 时页面照常分析（页面侧数据面）**：离线页（24061）的数据面门控加入两个页面侧信号——`state.tosuDataSeen`（`socketHandlers.js` 在 `applyBeatmapState` 里置位）与 `state.shellOsuNativeAlive`（契约 v6：原生端点覆盖真的生效）。页面自己的 tosu socket 收到过载荷、或壳的原生端点覆盖已激活，就放行（`analysis.js` 的两处离线门控与 `sourceManager.js:130,197`），因此"tosu 在跑、但壳没有 `tosu.env`（探测不到 `tosuOnline`）"的机器上卡片不再停在 `Waiting for a data source (Etterna/Malody or tosu)...`；同时 1.2s 的延迟初始重算不再白等（`main.js` 把兜底定时器登记在 `state.recalcTimerId` 上，tosu 载荷一到 `scheduleRecompute` 就清掉它并在 200ms 内计算）。

**契约 v14 与版本号（当前状态）**：桥契约已升到 **v14**（v3→…→v10；v7 = Malody Holds/Taps 的 `cvtFlag`，v8 = LaneAcc 逐判定事件（未发布），v9 = 命名统一（上行帧 `laneacc_sync`），v10 = 原始 ReplayFrame，v11 = 回放暂停 `replay_pauses` / `replay_pauses_sync`，v12 = stable/ppysb `play.seed` / `resultsScreen.seed`，v13 = 窗口 8 方向缩放 `control.resizeStart` 与 Linux lazer LaneAcc 就绪位 `sources.osu.lazerLaneAccReady`，v14 = LaneAcc `session`/`offset` 流有序元数据、单连接有序 `laneacc_sync` 投递与 `PlayerLoader` 重试隔离），v6 = `sources.osu` 端点下发 + 24062 兼容 origin + 壳主窗策略，见 §3d。`_VERSION`（`index.js:4`）与 `metadata.txt` `Version` **当前均为 `3.1.0`**——契约升级本身**不要求**插件版本号变化（版本号只随插件功能/发布节奏走）。页面接受区间 `[3,14]`：**使用陈旧 tosu 静态页的壳用户**在 hello 握手会因 `contract` 越界进入终态（页面提示更新插件并停止重连），外部源与原生传输全部不可用——这类用户必须**更新插件文件**。

**本次改动带来的壳侧可见行为变化（摘要，详见 [osu-native-source.md](osu-native-source.md) 与 `docs/breakings/2026-09-30-osu-native-memory.md`）**：① 主窗缺省落 24061（`osuTransport:"tosu"` 才恢复旧策略）；② 冷启动/游戏重启后卡片会有 13–23 s 的扫描提示（`#osu-scan-hint`）；③ 抓谱面文件在壳原生端点上瞬态失败时按阶梯静默重试（最长约 25 s，覆盖一次读取器重扫）；④ lazer 目标上的字段缺口（背景/音频），逐条进 `sources.osu.degradedFields`；⑤ `offsets/`（包含 stable 与 lazer 偏移表及签名清单）随壳分发，`release.ps1` 自动带上它并编译 `gen.exe`。（2026-11 更新：lazer 的 mods、`resultsScreen.hits` 与 `play.hits` 均已可用——mods 走 `SelectedMods` 链，`resultsScreen.hits` 走表新增的 `results` 段，`play.hits` 走 `score.score_result_counts`；一键生成只在同版本内保留旧表的 `score`/`results` 段；lazer 更新后需在新版本游玩/回放与结算屏分别生成，跨版本旧表不参与补段；仅缺背景/音频，见 osu-native-source.md §6.3。）

**偏移表远程更新（2026-11-26）**：manifest 升级到 schema 3，新增 `manifest_signature`；更新门从字符串版本改为单调 `revision`（stable/ppysb 表内写 revision，lazer 由 `lazer_version` 推导）。客户端只接受白名单 client / 安全文件名，下载带超时/重试/大小上限；验签、schema、revision、写盘失败会按表返回 `partial`/`error` 并在设置页显示失败表名，不再静默报成功。详见 [osu-native-source.md](osu-native-source.md) §3.4 与 `desktop/offsets/README.md`。
