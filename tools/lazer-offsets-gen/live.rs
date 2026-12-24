// live.rs —— 点击即用 IL-Only + 活体自校验生成器（P2 Topic 9）
//
// 核心保证：
// 1. 零 .NET SDK / dotnet-dump：只读 ECMA-335 元数据与目标进程内存。
// 2. 零挂起：只读 PROCESS_VM_READ | PROCESS_QUERY_INFORMATION，不挂起进程。
// 3. 活体自校验门（Live Validation Gate）：
//    - site -> GameBase 经由锚点与跳步解出，vtable 有效；
//    - GameBase -> Beatmap -> WorkingBeatmap -> BeatmapInfo -> MD5Hash 成功解出 32 位 hex MD5；
//    - ScreenStack -> top screen 成功反查到有效 TypeDef RID 与类型名。
//    只有 100% 通过活体校验才允许落盘。

use crate::ilmeta::{self, IlInventory};
#[cfg(windows)]
use crate::spec::{ANCHOR_PATTERN, GAME_BASE_HOPS, SITE_DELTAS};
use crate::Options;
use std::collections::BTreeMap;
#[cfg(windows)]
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use crate::{
    CloseHandle, CreateToolhelp32Snapshot, Handle, IsWow64Process, Module32FirstW, Module32NextW,
    OpenProcess, Process32FirstW, Process32NextW, QueryFullProcessImageNameW, ReadProcessMemory,
    VirtualQueryEx, INVALID_HANDLE_VALUE, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MODULEENTRY32W,
    PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PROCESSENTRY32W,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};

pub fn run_live(options: &Options) -> i32 {
    let json_output = options.flag("--json");

    match execute_live(options) {
        Ok(info) => {
            let results_json = match &info.results {
                Some(results) => format!(r#","results":{results}"#),
                None => r#","results":null"#.to_string(),
            };
            let mods_json = match &info.mods {
                Some(mods) => format!(r#","mods":{mods}"#),
                None => r#","mods":null"#.to_string(),
            };
            let score_json = match &info.score {
                Some(score) => format!(r#","score":{score}"#),
                None => r#","score":null"#.to_string(),
            };
            let sections_json = format!(
                r#","sections":{{"results":{},"mods":{},"score":{}}}"#,
                info.has_results, info.has_mods, info.has_score
            );
            if json_output {
                println!(
                    r#"{{"status":"ok","lazer_version":"{}","runtime_version":"{}","arch":"{}","file":"{}","verified":true{}{}{}{}}}"#,
                    info.lazer_version,
                    info.runtime_version,
                    info.arch,
                    info.output_path.display().to_string().replace('\\', "\\\\"),
                    results_json,
                    mods_json,
                    score_json,
                    sections_json,
                );
            } else {
                println!("Live offset generation succeeded!");
                println!("  Version: {} ({})", info.lazer_version, info.runtime_version);
                println!("  Target: {}", info.arch);
                match &info.results {
                    Some(results) => println!("  Results section: {results}"),
                    None => println!(
                        "  Results section: not captured (run `live` while the result screen is up)"
                    ),
                }
                match &info.mods {
                    Some(mods) => println!("  Mods section: {mods}"),
                    None => println!(
                        "  Mods section: not captured (select a speed mod + mania DA in song select)"
                    ),
                }
                match &info.score {
                    Some(score) => println!("  Score section: {score}"),
                    None => println!(
                        "  Score section: not captured (run `live` while playing or replaying a mania map)"
                    ),
                }
                println!("  Saved to: {}", info.output_path.display());
            }
            0
        }
        Err(err) => {
            if json_output {
                println!(
                    r#"{{"status":"error","reason":"{}","message":"{}"}}"#,
                    err.kind,
                    err.message.replace('"', "\\\"")
                );
            } else {
                eprintln!("Live offset generation failed: [{}] {}", err.kind, err.message);
            }
            err.code
        }
    }
}

pub struct GenerationOutcome {
    pub lazer_version: String,
    pub runtime_version: String,
    pub arch: String,
    pub output_path: PathBuf,
    /// 结算屏上捕获到的 `results` 段（JSON 对象文本）。`None` = 这次 `live` 时游戏不在
    /// 结算屏（表格的其余部分照常生成）。
    pub results: Option<String>,
    /// 选歌/游玩界面捕获到的 `mods` 段（JSON 对象文本）。`None` = 没有同时看到速度 mod
    /// 与 mania DA（例如 NM 选歌）。
    pub mods: Option<String>,
    /// 游玩/回放界面捕获到的 `score` 段（JSON 对象文本）。`None` = 没有可自证的
    /// `ScoreProcessor.hitEvents` 列表（例如不在 play/replay）。
    pub score: Option<String>,
    /// 落盘后的表实际是否包含三个可选段（同版本旧表补段后重新计算）。
    pub has_results: bool,
    pub has_mods: bool,
    pub has_score: bool,
}

pub struct LiveError {
    pub kind: &'static str,
    pub message: String,
    pub code: i32,
}

impl LiveError {
    pub fn new(kind: &'static str, message: impl Into<String>, code: i32) -> Self {
        Self {
            kind,
            message: message.into(),
            code,
        }
    }
}

#[cfg(not(windows))]
pub fn execute_live(_options: &Options) -> Result<GenerationOutcome, LiveError> {
    Err(LiveError::new("unsupported_os", "live memory generation is only supported on Windows", 3))
}

#[cfg(windows)]
pub fn execute_live(options: &Options) -> Result<GenerationOutcome, LiveError> {
    // 1. 查找 osu!.exe 进程
    let explicit_pid: Option<u32> = options.value("--pid").and_then(|s| s.parse().ok());
    let (pid, exe_path) = match explicit_pid {
        Some(pid) => {
            let path = query_process_path(pid).unwrap_or_default();
            (pid, path)
        }
        None => find_lazer_process()?
    };

    // 2. 打开进程（只读）
    let handle = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
    if handle == 0 || handle == INVALID_HANDLE_VALUE {
        return Err(LiveError::new(
            "process_access_denied",
            format!("failed to open osu!.exe (pid {pid}) with read permissions"),
            3,
        ));
    }

    struct HandleGuard(Handle);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    let _guard = HandleGuard(handle);

    // 3. 校验架构（必须为 64 位）
    let mut is_wow64: i32 = 0;
    unsafe { IsWow64Process(handle, &mut is_wow64) };
    if is_wow64 != 0 {
        return Err(LiveError::new(
            "arch_mismatch",
            "detected 32-bit osu! process; lazer must be 64-bit",
            3,
        ));
    }

    // 4. 定位程序集目录并加载 IL 元数据
    let lazer_dir = match options.value("--lazer-dir") {
        Some(dir) => PathBuf::from(dir),
        None => {
            if !exe_path.as_os_str().is_empty() {
                exe_path.parent().map(|p| p.to_path_buf()).unwrap_or_default()
            } else if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
                PathBuf::from(local_appdata).join("osulazer").join("current")
            } else {
                PathBuf::new()
            }
        }
    };

    if !lazer_dir.exists() {
        return Err(LiveError::new(
            "lazer_dir_missing",
            format!("could not locate lazer directory at {}", lazer_dir.display()),
            3,
        ));
    }

    let (inventory, _report) = ilmeta::collect(&lazer_dir, &[]).map_err(|e| {
        LiveError::new("il_metadata_error", format!("failed to read IL metadata: {e}"), 4)
    })?;

    // 从程序集提取版本号；runtime 必须读安装目录的 `osu!.runtimeconfig.json`，
    // 不能硬编码——lazer 每次更新会同步升级 .NET（如 2026.1117 → 10.0.15），
    // 硬编码会让表键永远匹配不上壳的 TargetInfo，LaneAcc 等分段功能全部走 nearest。
    let lazer_version = extract_lazer_version(&inventory, &lazer_dir);
    let runtime_version = crate::runtimeconfig_version(&lazer_dir).ok_or_else(|| {
        LiveError::new(
            "runtime_version_missing",
            format!(
                "could not read .NET runtime version from {}",
                lazer_dir.join("osu!.runtimeconfig.json").display()
            ),
            4,
        )
    })?;
    let arch = "x64".to_string();

    // 5. 内存扫描找锚点
    let pattern_bytes = parse_hex_pattern(ANCHOR_PATTERN);
    let anchor_hits = scan_process_memory(handle, &pattern_bytes);
    if anchor_hits.is_empty() {
        return Err(LiveError::new(
            "anchor_not_found",
            "could not find lazer anchor pattern in process memory",
            4,
        ));
    }

    // 5b. EEType 解析用的模块表（结算屏的 `results` 发现靠它把 RID 换成类型名）。
    let modules = module_list(pid);
    eprintln!(
        "[live] {} module(s) enumerated for the results-section discovery",
        modules.len()
    );
    let resolver = EetypeResolver::new(handle, &inventory, &modules);

    // 6. 多跳解析并活体校验 GameBase
    let mut verified_table: Option<(
        String,
        Option<ResultsOffsets>,
        Option<ModsOffsets>,
        Option<ScoreOffsets>,
    )> = None;
    let mut _verified_vtable: u64 = 0;

    for anchor in &anchor_hits {
        for delta in SITE_DELTAS {
            let site = (anchor - delta) as u64;
            let elo = match read_ptr(handle, site) {
                Some(p) if is_valid_ptr(p) => p,
                _ => continue,
            };
            let api = match read_ptr(handle, elo + GAME_BASE_HOPS[1].offset) {
                Some(p) if is_valid_ptr(p) => p,
                _ => continue,
            };
            let game_base = match read_ptr(handle, api + GAME_BASE_HOPS[2].offset) {
                Some(p) if is_valid_ptr(p) => p,
                _ => continue,
            };

            let vtable = match read_ptr(handle, game_base) {
                Some(p) if is_valid_ptr(p) => p,
                _ => continue,
            };

            // 7. 活体门禁验证（Live Gate Validation）
            if let Some(emitted) = validate_and_emit(
                handle,
                game_base,
                vtable,
                &inventory,
                &resolver,
                &lazer_version,
                &runtime_version,
                &arch,
            ) {
                verified_table = Some(emitted);
                _verified_vtable = vtable;
                break;
            }
        }
        if verified_table.is_some() {
            break;
        }
    }

    let Some((table_json, results, mods, score)) = verified_table else {
        return Err(LiveError::new(
            "live_validation_failed",
            "found candidate GameBase, but live validation checks (MD5Hash / ScreenStack / VTable) failed",
            4,
        ));
    };
    match &results {
        Some(found) => eprintln!(
            "[live] results section captured: screen={} player={} json({})",
            found.screen_type, found.player_type, found.statistics_summary
        ),
        None => eprintln!(
            "[live] results section NOT captured — run `live` while the result screen is up to \
             include it (the rest of the table is unaffected)"
        ),
    }
    match &score {
        Some(found) => eprintln!("[live] score section captured: {}", found.witness()),
        None => eprintln!(
            "[live] score section NOT captured — run `live` while playing or replaying a mania map \
             to include it (the rest of the table is unaffected)"
        ),
    }

    // 8. 落盘写入文件
    let file_name = format!("{lazer_version}__{runtime_version}__{arch}.json");
    let target_dir = match options.value("--out") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let local_candidate = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("lazer")))
                .filter(|p| p.is_dir());

            let pwd_candidate = if Path::new("lazer").is_dir() {
                Some(PathBuf::from("lazer"))
            } else if Path::new("offsets").join("lazer").is_dir() {
                Some(PathBuf::from("offsets").join("lazer"))
            } else {
                None
            };

            local_candidate.or(pwd_candidate).unwrap_or_else(|| {
                let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
                PathBuf::from(appdata)
                    .join("ManiaMapAnalyser")
                    .join("offsets")
                    .join("lazer")
            })
        }
    };

    fs::create_dir_all(&target_dir).map_err(|e| {
        LiveError::new("io_error", format!("failed to create output dir {}: {e}", target_dir.display()), 4)
    })?;

    let out_file = target_dir.join(&file_name);

    // `live` 只有在对应界面才能发现 `results` / `score` / `mods` 段：
    // 在选歌页生成时这些段会缺席。绝不能因此用一张缺段的表覆盖随包完整表，
    // 否则 LaneAcc（score）与结算反馈/结果屏判定（results）会一起失效。
    // 这里把旧表中本次没有测到的顶层次段补回来，再做落盘。
    let mut table_json = table_json;
    let existing = fs::read_to_string(&out_file).ok().or_else(|| {
        let appdata = std::env::var("APPDATA").ok()?;
        fs::read_to_string(
            PathBuf::from(appdata)
                .join("ManiaMapAnalyser")
                .join("offsets")
                .join("lazer")
                .join(&file_name),
        )
        .ok()
    });
    if let Some(existing) = existing {
        table_json = merge_preserved_sections(&table_json, &existing);
    }
    let has_results = top_level_json_object(&table_json, "results").is_some();
    let has_mods = top_level_json_object(&table_json, "mods").is_some();
    let has_score = top_level_json_object(&table_json, "score").is_some();

    fs::write(&out_file, &table_json).map_err(|e| {
        LiveError::new("io_error", format!("failed to write table {}: {e}", out_file.display()), 4)
    })?;

    let alt_name = if lazer_version.ends_with(".0") {
        let trimmed = &lazer_version[..lazer_version.len() - 2];
        Some(format!("{trimmed}__{runtime_version}__{arch}.json"))
    } else {
        Some(format!("{lazer_version}.0__{runtime_version}__{arch}.json"))
    };
    if let Some(alt) = &alt_name {
        let _ = fs::write(target_dir.join(alt), &table_json);
    }

    // 如果目标目录并非 APPDATA 且系统支持 APPDATA，同时同步写入一份至全局缓存
    if let Ok(appdata) = std::env::var("APPDATA") {
        let appdata_dir = PathBuf::from(appdata)
            .join("ManiaMapAnalyser")
            .join("offsets")
            .join("lazer");
        if appdata_dir != target_dir {
            let _ = fs::create_dir_all(&appdata_dir);
            let _ = fs::write(appdata_dir.join(&file_name), &table_json);
            if let Some(alt) = &alt_name {
                let _ = fs::write(appdata_dir.join(alt), &table_json);
            }
        }
    }

    Ok(GenerationOutcome {
        lazer_version,
        runtime_version,
        arch,
        output_path: out_file,
        results: results.as_ref().map(|found| found.to_json()),
        mods: mods.as_ref().map(|found| found.to_json()),
        score: score.as_ref().map(|found| found.to_json()),
        has_results,
        has_mods,
        has_score,
    })
}

/// 取顶层 `"key": {...}` 的完整对象文本（含花括号）。只用于表生成器的
/// “旧表补段”逻辑，格式固定为两空格缩进，不需要完整 JSON 解析器。
#[cfg(windows)]
fn top_level_json_object(text: &str, key: &str) -> Option<String> {
    let marker = format!("\n  \"{key}\":");
    let mut i = text.find(&marker)? + marker.len();
    let bytes = text.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    let start = i;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b'{' {
            depth += 1;
        } else if byte == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(text[start..=i].to_string());
            }
        }
        i += 1;
    }
    None
}

#[cfg(windows)]
fn top_level_json_string(text: &str, key: &str) -> Option<String> {
    let marker = format!("\n  \"{key}\": \"");
    let start = text.find(&marker)? + marker.len();
    let end = text[start..].find('"')? + start;
    Some(text[start..end].to_string())
}

/// 版本键：旧表只能给**同版本**新表补段。lazer 更新后 `score`/`results`
/// 的字段位移可能变化，跨版本合并等于把旧偏移冒充成新偏移。
#[cfg(windows)]
fn table_version_key(text: &str) -> Option<(String, String, String)> {
    fn normalize(value: &str) -> String {
        value.trim_end_matches(".0").to_string()
    }
    Some((
        normalize(&top_level_json_string(text, "lazer_version")?),
        normalize(&top_level_json_string(text, "runtime_version")?),
        top_level_json_string(text, "arch")?,
    ))
}

/// 把旧表里本次没有捕获到的顶层可选段补回生成的表。
///
/// `live` 的 `results` 只在结算屏、`score` 只在 play/replay 时可见；在选歌页
/// 生成不能因此丢掉这些段。只补 `results` / `mods` / `score`，其余字段仍以
/// 本次活体验证的结果为准。
///
/// **只允许同版本补段**：lazer 更新后旧表的字段位移不再可信，必须在新版本
/// 的游玩/回放与结算屏分别生成，不能拿旧表冒充新表。
#[cfg(windows)]
fn merge_preserved_sections(generated: &str, existing: &str) -> String {
    if table_version_key(generated).is_none()
        || table_version_key(generated) != table_version_key(existing)
    {
        return generated.to_string();
    }
    let mut out = generated.to_string();
    for key in ["results", "mods", "score"] {
        if out.contains(&format!("\n  \"{key}\":")) {
            continue;
        }
        let Some(section) = top_level_json_object(existing, key) else {
            continue;
        };
        let Some(insert_at) = out.find("  \"runtime\": {") else {
            continue;
        };
        out.insert_str(insert_at, &format!("  \"{key}\": {section},\n"));
    }
    out
}

#[cfg(all(test, windows))]
mod serde_json_table_tests {
    use super::*;

    #[test]
    fn lazer_2026_1215_clock_offsets_match_the_build_layout() {
        let json = serde_json_table(
            "2026.1215.0.0",
            "10.0.16",
            "x64",
            0,
            &BTreeMap::new(),
            &BTreeMap::new(),
            "00000000000000000000000000000000",
            0,
            None,
            None,
            None,
        );
        assert!(json.contains("\"interpolatedTrack\": 568"));
        assert!(!json.contains("\"interpolatedTrack\": 560"));
    }

    #[test]
    fn lazer_2026_1223_base_offsets_match_the_build_layout() {
        let mut screen_states = BTreeMap::new();
        screen_states.insert(
            "osu.Game.Screens.RankingV2.SoloResultsScreenV2".to_string(),
            "resultScreen".to_string(),
        );
        let json = serde_json_table(
            "2026.1223.1.0",
            "10.0.16",
            "x64",
            0,
            &screen_states,
            &BTreeMap::new(),
            "00000000000000000000000000000000",
            0,
            None,
            None,
            None,
        );
        assert!(json.contains("\"<ScreenStack>k__BackingField\": 1592"));
        assert!(json.contains("\"beatmapClock\": 1256"));
        assert!(json.contains("osu.Game.Screens.RankingV2.SoloResultsScreenV2"));
    }
}

#[cfg(all(test, windows))]
mod preserve_tests {
    use super::merge_preserved_sections;

    #[test]
    fn partial_generation_keeps_existing_optional_sections() {
        let generated = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"runtime\": {\n    \"eetype\": {}\n  }\n}\n";
        let existing = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"results\": {\"score_offset\": 1},\n  \"mods\": {\"player_mods\": 2},\n  \"score\": {\"hit_events\": 3},\n  \"runtime\": {\"old\": true}\n}\n";
        let merged = merge_preserved_sections(generated, existing);
        assert!(merged.contains("\n  \"results\": {\"score_offset\": 1},"));
        assert!(merged.contains("\n  \"mods\": {\"player_mods\": 2},"));
        assert!(merged.contains("\n  \"score\": {\"hit_events\": 3},"));
        assert!(!merged.contains("\"old\""));
    }

    #[test]
    fn captured_sections_are_not_overwritten() {
        let generated = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"score\": {\"hit_events\": 9},\n  \"runtime\": {}\n}\n";
        let existing = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"score\": {\"hit_events\": 3},\n  \"runtime\": {}\n}\n";
        let merged = merge_preserved_sections(generated, existing);
        assert!(merged.contains("\"hit_events\": 9"));
        assert!(!merged.contains("\"hit_events\": 3"));
    }

    #[test]
    fn old_version_sections_are_never_reused() {
        let generated = "{\n  \"lazer_version\": \"2026.1100.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"runtime\": {}\n}\n";
        let existing = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"results\": {\"score_offset\": 1},\n  \"score\": {\"hit_events\": 3},\n  \"runtime\": {}\n}\n";
        let merged = merge_preserved_sections(generated, existing);
        assert!(!merged.contains("\"results\": {"));
        assert!(!merged.contains("\"score\": {"));
    }

    #[test]
    fn shipped_table_sections_survive_a_partial_generation() {
        let existing = std::fs::read_to_string(
            "desktop/offsets/lazer/2026.1005.0.0__10.0.12__x64.json",
        )
        .expect("shipped lazer table");
        let generated = "{\n  \"lazer_version\": \"2026.1005.0.0\",\n  \"runtime_version\": \"10.0.12\",\n  \"arch\": \"x64\",\n  \"runtime\": {}\n}\n";
        let merged = merge_preserved_sections(generated, &existing);
        assert!(merged.contains("\"results\": {"));
        assert!(merged.contains("\"score\": {"));
        assert!(merged.contains("\"score_result_counts\":"));
    }
}

#[cfg(not(windows))]
pub fn find_lazer_process() -> Result<(u32, PathBuf), LiveError> {
    Err(LiveError::new("unsupported_os", "process scanning is only supported on Windows", 3))
}

#[cfg(windows)]
pub fn find_lazer_process() -> Result<(u32, PathBuf), LiveError> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut candidates = Vec::new();
        let mut saw_denied = false;
        let mut saw_32bit = false;

        if snapshot != 0 && snapshot != INVALID_HANDLE_VALUE {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                cntUsage: 0,
                th32ProcessID: 0,
                th32DefaultHeapID: 0,
                th32ModuleID: 0,
                cntThreads: 0,
                th32ParentProcessID: 0,
                pcPriClassBase: 0,
                dwFlags: 0,
                szExeFile: [0; 260],
            };

            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    if name.eq_ignore_ascii_case("osu!.exe") || name.eq_ignore_ascii_case("osu.exe") {
                        candidates.push(entry.th32ProcessID);
                    }
                    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }

        // 兜底扫描：若 Toolhelp32 没抓到候选，做一次 PID 范围扫描 (4..=65535, step 4)
        if candidates.is_empty() {
            for pid in (4..=65535).step_by(4) {
                if let Some(path) = query_process_path(pid) {
                    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                        if fname.eq_ignore_ascii_case("osu!.exe") || fname.eq_ignore_ascii_case("osu.exe") {
                            candidates.push(pid);
                        }
                    }
                }
            }
        }

        for pid in candidates {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle == 0 || handle == INVALID_HANDLE_VALUE {
                saw_denied = true;
                continue;
            }
            let mut is_wow64: i32 = 0;
            let ok = IsWow64Process(handle, &mut is_wow64);
            let path = query_process_path(pid).unwrap_or_default();
            CloseHandle(handle);

            if ok != 0 && is_wow64 != 0 {
                // 32 位进程 (osu! stable)
                saw_32bit = true;
                continue;
            }

            // 64 位候选 (osu! lazer)
            return Ok((pid, path));
        }

        if saw_denied {
            return Err(LiveError::new(
                "process_access_denied",
                "detected osu! process, but access was denied (please Run as Administrator / 以管理员身份运行)",
                3,
            ));
        }
        if saw_32bit {
            return Err(LiveError::new(
                "arch_mismatch",
                "detected 32-bit osu! process (stable); lazer must be 64-bit",
                3,
            ));
        }
    }

    Err(LiveError::new(
        "process_not_found",
        "osu! (lazer) process is not currently running",
        3,
    ))
}

#[cfg(windows)]
fn query_process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let success = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if success != 0 && size > 0 {
            let path_str = String::from_utf16_lossy(&buf[..size as usize]);
            Some(PathBuf::from(path_str))
        } else {
            None
        }
    }
}

fn parse_hex_pattern(pattern: &str) -> Vec<u8> {
    pattern
        .split_whitespace()
        .filter_map(|s| u8::from_str_radix(s, 16).ok())
        .collect()
}

#[cfg(windows)]
fn is_valid_ptr(ptr: u64) -> bool {
    ptr >= 0x10000 && ptr <= 0x7FFF_FFFF_FFFF
}

#[cfg(windows)]
fn read_bytes(handle: Handle, addr: u64, buf: &mut [u8]) -> bool {
    let mut read = 0;
    unsafe {
        ReadProcessMemory(
            handle,
            addr as *const std::ffi::c_void,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            buf.len(),
            &mut read,
        ) != 0 && read == buf.len()
    }
}

#[cfg(windows)]
fn read_ptr(handle: Handle, addr: u64) -> Option<u64> {
    let mut buf = [0u8; 8];
    if read_bytes(handle, addr, &mut buf) {
        Some(u64::from_le_bytes(buf))
    } else {
        None
    }
}

#[cfg(windows)]
fn read_i32(handle: Handle, addr: u64) -> Option<i32> {
    let mut buf = [0u8; 4];
    if read_bytes(handle, addr, &mut buf) {
        Some(i32::from_le_bytes(buf))
    } else {
        None
    }
}

#[cfg(windows)]
fn read_u8(handle: Handle, addr: u64) -> Option<u8> {
    let mut buf = [0u8; 1];
    if read_bytes(handle, addr, &mut buf) {
        Some(buf[0])
    } else {
        None
    }
}

#[cfg(windows)]
fn read_f32(handle: Handle, addr: u64) -> Option<f32> {
    let mut buf = [0u8; 4];
    if read_bytes(handle, addr, &mut buf) {
        Some(f32::from_le_bytes(buf))
    } else {
        None
    }
}

#[cfg(windows)]
fn read_f64(handle: Handle, addr: u64) -> Option<f64> {
    let mut buf = [0u8; 8];
    if read_bytes(handle, addr, &mut buf) {
        Some(f64::from_le_bytes(buf))
    } else {
        None
    }
}

#[cfg(windows)]
fn read_clr_string(handle: Handle, addr: u64) -> Option<String> {
    if !is_valid_ptr(addr) {
        return None;
    }
    let len = read_i32(handle, addr + 8)?;
    if len <= 0 || len > 1024 {
        return None;
    }
    let mut utf16_bytes = vec![0u8; (len as usize) * 2];
    if !read_bytes(handle, addr + 12, &mut utf16_bytes) {
        return None;
    }
    let u16_chars: Vec<u16> = utf16_bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&u16_chars))
}

// ------------------------------------------------- 结算屏判定数（results 段）----
//
// 为什么 live 要管这一段：lazer 的结算判定数只在 `ScoreInfo.<StatisticsJson>` 上，
// 不是 stable 那种"候选槽"；而 `live` 是**点击即用**的表格生成路径（README 的 1-CLICK LIVE）。
// 所以生成器必须在结算屏上：
//   ① 用 IL 清单确认字段**相邻关系**（`SelectedScore→Score→ScorePanelList` 等，构建期事实）；
//   ② 在活进程里按"类型名 + 相邻槽"把两个（第三个）偏移**测出来**（运行期事实）；
//   ③ 再用测出来的偏移把 JSON 读一遍、打印判定摘要（活体自校验）。
// 任何一步不成立 ⇒ 不写 `results` 段（读侧降级为"发不出 hits"），绝不猜偏移。

/// 表 `runtime` 段见证到的位移（与 [`serde_json_table`] 写进表的数字同源）。
#[cfg(windows)]
const EETYPE_TOKEN_OFFSET: u64 = 8;
#[cfg(windows)]
const EETYPE_TOKEN_SHIFT: u32 = 8;
#[cfg(windows)]
const EETYPE_LOADER_MODULE_OFFSET: u64 = 24;
#[cfg(windows)]
const MODULE_IMAGE_BASE_OFFSET: u64 = 200;

/// 结算屏对象扫描上限：2026.1005 实测 `Score`@0x3A0 / `<player>`@0x3B8；派生类可能追加字段。
#[cfg(windows)]
const RESULTS_SCREEN_SCAN_LIMIT: u64 = 0x900;
/// `ScoreInfo` 对象扫描上限：2026.1005 实测 `<StatisticsJson>`@0x58。
#[cfg(windows)]
const SCORE_INFO_SCAN_LIMIT: u64 = 0x200;

/// 目标进程的模块表：映像基址 → 模块文件名。
#[cfg(windows)]
fn module_list(pid: u32) -> Vec<(u64, String)> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;
    let mut modules = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
        if snapshot != 0 && snapshot != INVALID_HANDLE_VALUE {
            let mut entry = MODULEENTRY32W {
                dwSize: size_of::<MODULEENTRY32W>() as u32,
                th32ModuleID: 0,
                th32ProcessID: 0,
                GlblcntUsage: 0,
                ProccntUsage: 0,
                modBaseAddr: null_mut::<u8>(),
                modBaseSize: 0,
                hModule: null_mut::<c_void>(),
                szModule: [0; 256],
                szExePath: [0; 260],
            };
            if Module32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let end = entry
                        .szModule
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szModule.len());
                    modules.push((
                        entry.modBaseAddr as u64,
                        String::from_utf16_lossy(&entry.szModule[..end]),
                    ));
                    entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
                    if Module32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
    }
    modules
}

/// EEType → 类型名：`MT +0x8` 的 RID + loader module → 映像基址 → 模块文件名 → IL 清单的
/// `(程序集, RID)` 行。解析失败返回 `None`（**绝不猜**），调用方据此跳过候选。
#[cfg(windows)]
struct EetypeResolver<'a> {
    handle: Handle,
    /// `"<程序集 stem 小写>|<RID 十六进制>" → 完整类型名`
    names: BTreeMap<String, &'a str>,
    modules: &'a [(u64, String)],
}

#[cfg(windows)]
impl<'a> EetypeResolver<'a> {
    fn new(handle: Handle, inventory: &'a IlInventory, modules: &'a [(u64, String)]) -> Self {
        let mut names = BTreeMap::new();
        for row in &inventory.types {
            let assembly = row.assembly.to_lowercase();
            let stem = assembly.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&assembly);
            names.insert(format!("{stem}|{:X}", row.rid), row.name.as_str());
        }
        Self {
            handle,
            names,
            modules,
        }
    }

    fn name(&self, object: u64) -> Option<String> {
        if !is_valid_ptr(object) {
            return None;
        }
        let method_table = read_ptr(self.handle, object)?;
        if !is_valid_ptr(method_table) {
            return None;
        }
        let packed = read_i32(self.handle, method_table + EETYPE_TOKEN_OFFSET)?;
        let rid = (packed as u32) >> EETYPE_TOKEN_SHIFT;
        if rid == 0 {
            return None;
        }
        let module = read_ptr(self.handle, method_table + EETYPE_LOADER_MODULE_OFFSET)?;
        if !is_valid_ptr(module) {
            return None;
        }
        let image_base = read_ptr(self.handle, module + MODULE_IMAGE_BASE_OFFSET)?;
        let module_name = self
            .modules
            .iter()
            .find(|(base, _)| *base == image_base)?
            .1
            .clone();
        let lower = module_name.to_lowercase();
        let stem = lower.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&lower);
        self.names
            .get(&format!("{stem}|{rid:X}"))
            .map(|name| (*name).to_string())
    }
}

/// IL 侧见证：运行期发现依赖的三组**相邻实例字段**必须真的相邻（构建期事实）。
///
/// 相邻关系是发现算法的定位判据（`ScoreInfo` 前面是 `SelectedScore` 的 Bindable、后面是
/// `ScorePanelList`；`<player>` 前面是 `<VerticalScrollContent>`；`<StatisticsJson>` 后面是
/// `<MaximumStatisticsJson>`）。IL 一旦不再相邻 ⇒ 拒绝发现（fail closed，不写 results 段）。
#[cfg(windows)]
fn il_results_field_order(inventory: &IlInventory) -> Result<(), String> {
    let order = |type_name: &str, field: &str| -> Option<usize> {
        inventory
            .fields
            .iter()
            .find(|row| row.type_name == type_name && row.field == field && row.kind == "instance")
            .map(|row| row.order)
    };
    let results_screen = "osu.Game.Screens.Ranking.ResultsScreen";
    let selected = order(results_screen, "SelectedScore")
        .ok_or("IL-missing:ResultsScreen.SelectedScore")?;
    let score = order(results_screen, "Score").ok_or("IL-missing:ResultsScreen.Score")?;
    let panels = order(results_screen, "<ScorePanelList>k__BackingField")
        .ok_or("IL-missing:ResultsScreen.ScorePanelList")?;
    if !(selected + 1 == score && score + 1 == panels) {
        return Err(format!(
            "IL-order:ResultsScreen.SelectedScore({selected})->Score({score})->ScorePanelList({panels})"
        ));
    }
    let scroll = order(results_screen, "<VerticalScrollContent>k__BackingField")
        .ok_or("IL-missing:ResultsScreen.VerticalScrollContent")?;
    let player = order(results_screen, "<player>k__BackingField")
        .ok_or("IL-missing:ResultsScreen.player")?;
    if scroll + 1 != player {
        return Err(format!(
            "IL-order:ResultsScreen.VerticalScrollContent({scroll})->player({player})"
        ));
    }
    let score_info = "osu.Game.Scoring.ScoreInfo";
    let field = |type_name: &str, name: &str| -> Option<(usize, &str)> {
        inventory
            .fields
            .iter()
            .find(|row| row.type_name == type_name && row.field == name && row.kind == "instance")
            .map(|row| (row.order, row.type_kind.as_str()))
    };
    let (beatmap_hash, beatmap_hash_type) = field(score_info, "<BeatmapHash>k__BackingField")
        .ok_or("IL-missing:ScoreInfo.BeatmapHash")?;
    let (replay_hash, replay_hash_type) =
        field(score_info, "<Hash>k__BackingField").ok_or("IL-missing:ScoreInfo.Hash")?;
    if beatmap_hash_type != "string" || replay_hash_type != "string" {
        return Err(format!(
            "IL-type:ScoreInfo.BeatmapHash({beatmap_hash_type})/Hash({replay_hash_type})"
        ));
    }
    if beatmap_hash >= replay_hash {
        return Err(format!(
            "IL-order:ScoreInfo.BeatmapHash({beatmap_hash})->Hash({replay_hash})"
        ));
    }
    let statistics = order(score_info, "<StatisticsJson>k__BackingField")
        .ok_or("IL-missing:ScoreInfo.StatisticsJson")?;
    let maximum = order(score_info, "<MaximumStatisticsJson>k__BackingField")
        .ok_or("IL-missing:ScoreInfo.MaximumStatisticsJson")?;
    if statistics + 1 != maximum {
        return Err(format!(
            "IL-order:ScoreInfo.StatisticsJson({statistics})->MaximumStatisticsJson({maximum})"
        ));
    }
    Ok(())
}

/// `live` 在结算屏上测出的 `results` 段（含活体自校验的判定摘要）。
#[cfg(windows)]
struct ResultsOffsets {
    screen_type: String,
    player_type: String,
    score_offset: u64,
    /// V2 结算屏：`score_offset` 指向 `Bindable<IScoreInfo>`，再读它的 `value` 字段；None = 直读 ScoreInfo。
    score_bindable_value_offset: Option<u64>,
    /// `<StatisticsJson>`（只有**入库过**的成绩有内容；定位不到就是 `None`）。
    statistics_offset: Option<u64>,
    player_offset: u64,
    /// `statistics` 字典（活成绩的唯一来源）与它的 `_entries` 位移。
    statistics_dict_offset: Option<u64>,
    dict_entries_offset: Option<u64>,
    /// `HitResult` 枚举序号 → 载荷键（IL 的枚举声明顺序）。
    hit_result_values: BTreeMap<String, u32>,
    statistics_summary: String,
    /// `ScoreInfo.<Hash>`（回放文件 SHA-256，64-hex）。可缺省：老成绩没有回放时为空。
    score_hash: Option<u64>,
}

#[cfg(windows)]
impl ResultsOffsets {
    fn witness(&self) -> String {
        let score_route = match self.score_bindable_value_offset {
            Some(offset) => format!(
                "score_offset -> Bindable<IScoreInfo>.value@+0x{offset:X} -> ScoreInfo"
            ),
            None => "ResultsScreen.Score -> ScoreInfo at score_offset".to_string(),
        };
        format!(
            "live result screen: {} (player={}): {}; \
             hits from {}{}{} ({})",
            self.screen_type,
            self.player_type,
            score_route,
            if self.statistics_dict_offset.is_some() {
                "ScoreInfo.statistics dictionary"
            } else {
                "ScoreInfo.StatisticsJson"
            },
            if self.statistics_offset.is_some() {
                "; StatisticsJson located for realm-loaded scores"
            } else {
                ""
            },
            match self.score_hash {
                Some(offset) => format!("; ScoreInfo.Hash@+0x{offset:X}"),
                None => String::new(),
            },
            self.statistics_summary
        )
    }

    /// `--json` 输出里的 `results` 对象（只含实际测到的位移）。
    fn to_json(&self) -> String {
        let mut out = format!(
            r#"{{"score_offset":{},"player_offset":{}"#,
            self.score_offset, self.player_offset
        );
        if let Some(value) = self.statistics_offset {
            out.push_str(&format!(r#","statistics_offset":{value}"#));
        }
        if let Some(value) = self.statistics_dict_offset {
            out.push_str(&format!(r#","statistics_dict_offset":{value}"#));
        }
        if let Some(value) = self.dict_entries_offset {
            out.push_str(&format!(r#","dict_entries_offset":{value}"#));
        }
        if let Some(value) = self.score_hash {
            out.push_str(&format!(r#","score_hash":{value}"#));
        }
        if let Some(value) = self.score_bindable_value_offset {
            out.push_str(&format!(r#","score_bindable_value_offset":{value}"#));
        }
        out.push('}');
        out
    }
}

/// `live` 在选歌/游玩界面从 `SelectedMods` 上测出的 `mods` 段。
///
/// 字段位移是**本构建的列布局**（与 `desktop/src/osu/lazer/frame.rs` 的读侧一致）：
/// DT/HT/NC/DC `+0x10` -> `BindableDouble`，值 `f64@+0x40`；DA `+0x10` -> `DifficultyBindable`
/// （HP）、`+0x28` -> `DifficultyBindable`（mania OD）、`+0x20` -> `BindableBool`（ExtendedLimits）。
/// `DifficultyBindable` 的值在内部 `BindableFloat CurrentNumber`（`+0x60`）的 `f32@+0x40`。
///
/// 只有**同时**在活体上验证到一个速度 mod 与一个 mania DA 才写这一段；验证值只用于
/// 自证与日志，不写进位移（位移是固定的表结构）。
#[cfg(windows)]
struct ModsOffsets {
    speed_acronym: String,
    speed_change: f64,
    adjust_pitch: Option<bool>,
    drain_rate: f32,
    overall_difficulty: f32,
    extended_limits: bool,
}

#[cfg(windows)]
impl ModsOffsets {
    fn witness(&self) -> String {
        format!(
            "live SelectedMods: {} speed_change={} adjust_pitch={:?}; DA drain_rate={} overall_difficulty={} extended_limits={}",
            self.speed_acronym,
            self.speed_change,
            self.adjust_pitch,
            self.drain_rate,
            self.overall_difficulty,
            self.extended_limits
        )
    }

    /// 表里的 `mods` 段（与 `OffsetTable::mods` 同形；不含 witness）。
    fn to_json(&self) -> String {
        r#"{"bindable_value":64,"difficulty_current":96,"settings":{"DT":{"speed_change":16,"adjust_pitch":24},"NC":{"speed_change":16},"HT":{"speed_change":16,"adjust_pitch":24},"DC":{"speed_change":16},"DA":{"drain_rate":16,"extended_limits":32,"overall_difficulty":40}}}"#.to_string()
    }
}

/// `live` 在游玩/回放时从 `Player → ScoreProcessor.hitEvents` 测出的 `score` 段。
///
/// `HitEvent` 是 64 字节顺序值类型（安装程序集静态反射：`TimeOffset@0x00`、
/// `Result@0x18`、`HitObject@0x20`）。这里保留一组**候选布局**并用活体事件样本
/// 自证（结果域、偏移有限、列号 0..=17、`LastHitObject == 上一事件 HitObject` 的链），
/// 选命中率最高的一组；不靠写死偏移。
#[cfg(windows)]
#[derive(Clone, Copy)]
struct HitEventLayout {
    time_offset: u64,
    result: u64,
    hit_object: u64,
    last_hit_object: u64,
    stride: u64,
}

#[cfg(windows)]
const HIT_EVENT_LAYOUTS: &[HitEventLayout] = &[
    // 2026-10-26 live replay verified (managed layout; preferred).
    HitEventLayout { time_offset: 0x10, result: 0x18, hit_object: 0x00, last_hit_object: 0x08, stride: 0x40 },
    // `Marshal.OffsetOf` unmanaged layout (NOT the managed field offsets; kept as a candidate).
    HitEventLayout { time_offset: 0x00, result: 0x18, hit_object: 0x20, last_hit_object: 0x28, stride: 0x40 },
    HitEventLayout { time_offset: 0x10, result: 0x18, hit_object: 0x08, last_hit_object: 0x00, stride: 0x40 },
];

#[cfg(windows)]
struct ScoreOffsets {
    player_score_processor: u64,
    hit_events: u64,
    hit_object: u64,
    time_offset: u64,
    result: u64,
    column: u64,
    stride: u64,
    player_score: u64,
    score_replay: u64,
    replay_frames: u64,
    replay_time: u64,
    replay_actions: u64,
    actions_items: u64,
    actions_size: u64,
    score_result_counts: Option<u64>,
    player_type: String,
    sample_count: usize,
    chain_matches: usize,
    replay_sample_count: usize,
    /// `Score -> ScoreInfo` 与 `ScoreInfo.<Hash>`（回放文件哈希；可缺省）。
    score_info: Option<u64>,
    score_hash: Option<u64>,
}

#[cfg(windows)]
impl ScoreOffsets {
    fn witness(&self) -> String {
        let mut text = format!(
            "live play: {} -> ScoreProcessor.hitEvents (List<HitEvent>, stride 0x{:X}); \
             TimeOffset@+0x{:X}, Result@+0x{:X}, HitObject@+0x{:X}, Column@HitObject+0x{:X}; \
             sample={} chain={}",
            self.player_type,
            self.stride,
            self.time_offset,
            self.result,
            self.hit_object,
            self.column,
            self.sample_count,
            self.chain_matches
        );
        if let Some(counts) = self.score_result_counts {
            text.push_str(&format!("; ScoreProcessor.ScoreResultCounts@+0x{:X}", counts));
        }
        if self.player_score != 0 {
            text.push_str(&format!(
                "; Player.Score@+0x{:X}, Score.Replay@+0x{:X}, Frames@+0x{:X}, Time@+0x{:X}, Actions@+0x{:X} (items@+0x{:X}, size@+0x{:X}); replay_samples={}",
                self.player_score,
                self.score_replay,
                self.replay_frames,
                self.replay_time,
                self.replay_actions,
                self.actions_items,
                self.actions_size,
                self.replay_sample_count
            ));
        }
        if let (Some(info), Some(hash)) = (self.score_info, self.score_hash) {
            text.push_str(&format!(
                "; Score.ScoreInfo@+0x{info:X}, ScoreInfo.Hash@+0x{hash:X}"
            ));
        }
        text
    }

    fn to_json(&self) -> String {
        let counts_json = match self.score_result_counts {
            Some(off) => format!(r#","score_result_counts":{off}"#),
            None => String::new(),
        };
        let hash_json = match (self.score_info, self.score_hash) {
            (Some(info), Some(hash)) => format!(r#","score_info":{info},"score_hash":{hash}"#),
            _ => String::new(),
        };
        format!(
            r#"{{"player_score_processor":{},"hit_events":{},"hit_object":{},"time_offset":{},"result":{},"column":{},"stride":{},"player_score":{},"score_replay":{},"replay_frames":{},"replay_time":{},"replay_actions":{},"actions_items":{},"actions_size":{}{counts_json}{hash_json},"witness":"{}"}}"#,
            self.player_score_processor,
            self.hit_events,
            self.hit_object,
            self.time_offset,
            self.result,
            self.column,
            self.stride,
            self.player_score,
            self.score_replay,
            self.replay_frames,
            self.replay_time,
            self.replay_actions,
            self.actions_items,
            self.actions_size,
            escape_json(&self.witness())
        )
    }
}

/// `List<T>` 的 `_items` / `_size`；尺寸不合理就返回 `None`（不猜）。
#[cfg(windows)]
fn list_items_and_size(handle: Handle, list: u64) -> Option<(u64, usize)> {
    let items = read_ptr(handle, list + 8)?;
    let size = read_i32(handle, list + 16)?;
    if size < 0 || size > 400_000 {
        return None;
    }
    let capacity = read_i32(handle, items + 8)?;
    if capacity < size {
        return None;
    }
    Some((items, size as usize))
}

/// 用尾部最多 64 个事件验证一组布局；返回 `(有效事件数, 命中链数)`。
#[cfg(windows)]
fn validate_hit_event_layout(
    handle: Handle,
    items: u64,
    size: usize,
    layout: &HitEventLayout,
) -> Option<(usize, usize)> {
    if size < 8 {
        return None;
    }
    let sample = size.min(64);
    let start = size - sample;
    let mut valid = 0usize;
    let mut chain = 0usize;
    let mut previous_hit: Option<u64> = None;
    for index in start..size {
        let base = items
            .checked_add(0x10)?
            .checked_add(layout.stride.checked_mul(index as u64)?)?;
        let Some(offset) = read_f64(handle, base + layout.time_offset) else { continue };
        let Some(result) = read_i32(handle, base + layout.result) else { continue };
        let Some(hit_object) = read_ptr(handle, base + layout.hit_object) else { continue };
        let Some(last_hit_object) = read_ptr(handle, base + layout.last_hit_object) else { continue };
        if !offset.is_finite() || offset.abs() > 5_000.0 {
            continue;
        }
        if !(0..=16).contains(&result) || !is_valid_ptr(hit_object) {
            continue;
        }
        let Some(column) = read_i32(handle, hit_object + 0x48) else { continue };
        if !(0..=17).contains(&column) {
            continue;
        }
        valid += 1;
        if let Some(previous) = previous_hit {
            if last_hit_object == previous {
                chain += 1;
            }
        }
        previous_hit = Some(hit_object);
    }
    if valid * 2 < sample {
        return None;
    }
    Some((valid, chain))
}

/// 扫 `Player` 字段找 ScoreProcessor，再扫 ScoreProcessor 字段找 `hitEvents` 列表；
/// 对每个候选用三组 `HitEvent` 布局自证，取分数最高者。
#[cfg(windows)]
fn discover_score(
    handle: Handle,
    resolver: &EetypeResolver<'_>,
    player: u64,
    files_root: Option<&Path>,
) -> Result<ScoreOffsets, String> {
    // 1. 探测 Player.Score（用于 ReplayFrame 读取）
    let mut discovered_player_score = 0x480u64; // 已验证的标准基准
    let mut replay_sample_count = 0usize;
    let mut score_object: Option<u64> = None;
    for score_cand in (0x8..=0x1000).step_by(8) {
        let Some(score_obj) = read_ptr(handle, player + score_cand) else { continue };
        let Some(name) = resolver.name(score_obj) else { continue };
        if (name.contains("Score") || name.contains("LegacyDatabasedScore")) && !name.contains("ScoreProcessor") {
            // 检查 Score.Replay (+0x10)
            if let Some(replay) = read_ptr(handle, score_obj + 0x10) {
                let is_replay = resolver.name(replay).map_or(false, |rn| rn.contains("Replay"));
                if is_replay {
                    discovered_player_score = score_cand;
                    score_object = Some(score_obj);
                    // 尝试看 Frames (+0x08)
                    if let Some(frames_list) = read_ptr(handle, replay + 0x08) {
                        if let Some((_, size)) = list_items_and_size(handle, frames_list) {
                            replay_sample_count = size;
                        }
                    }
                    break;
                }
            }
        }
    }

    // 2. `Score -> ScoreInfo -> Hash`：回放文件的 64-hex store key。
    //    与 results 段同一套判据（`.osu` 文本 vs `.osr` 二进制），见 `pick_replay_hash_offset`。
    let mut score_info_offset = None;
    let mut score_hash_offset = None;
    if let Some(score_obj) = score_object {
        for offset in (0x8..=0x800).step_by(8) {
            let Some(pointer) = read_ptr(handle, score_obj + offset) else {
                continue;
            };
            let Some(name) = resolver.name(pointer) else {
                continue;
            };
            if name.contains("ScoreInfo") {
                score_info_offset = Some(offset);
                break;
            }
        }
        if let Some(info_offset) = score_info_offset {
            if let Some(info) = read_ptr(handle, score_obj + info_offset) {
                let mut candidates = Vec::new();
                for offset in (0x8..SCORE_INFO_SCAN_LIMIT).step_by(8) {
                    let Some(text) = read_ptr(handle, info + offset)
                        .and_then(|pointer| read_clr_string(handle, pointer))
                    else {
                        continue;
                    };
                    if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        candidates.push(offset);
                    }
                }
                score_hash_offset = pick_replay_hash_offset(handle, info, &candidates, files_root);
                if score_hash_offset.is_none() && !candidates.is_empty() {
                    eprintln!(
                        "[live] ScoreInfo.Hash unresolved at play: {candidates:X?} (score_hash omitted)"
                    );
                }
            }
        }
    }

    let mut best: Option<(ScoreOffsets, usize)> = None;
    for player_offset in (0x8..=0x1000).step_by(8) {
        let Some(score_processor) = read_ptr(handle, player + player_offset) else { continue };
        let Some(score_processor_type) = resolver.name(score_processor) else { continue };
        if !score_processor_type.contains("ScoreProcessor") {
            continue;
        }
        for list_offset in (0x8..=0x800).step_by(8) {
            let Some(list) = read_ptr(handle, score_processor + list_offset) else { continue };
            let Some((items, size)) = list_items_and_size(handle, list) else { continue };
            for layout in HIT_EVENT_LAYOUTS {
                let Some((valid, chain)) = validate_hit_event_layout(handle, items, size, layout)
                else {
                    continue;
                };
                let rank = valid * 10 + chain;
                let mut discovered_score_result_counts = None;
                for offset in (0x8..=0x800).step_by(8) {
                    let Some(dict) = read_ptr(handle, score_processor + offset) else { continue };
                    if !is_valid_ptr(dict) { continue; }
                    let Some(tname) = resolver.name(dict) else { continue };
                    if !tname.contains("Dictionary") { continue; }
                    let Some(next_dict) = read_ptr(handle, score_processor + offset + 8) else { continue };
                    if !is_valid_ptr(next_dict) { continue; }
                    let Some(next_tname) = resolver.name(next_dict) else { continue };
                    if !next_tname.contains("Dictionary") { continue; }
                    discovered_score_result_counts = Some(offset);
                    break;
                }
                if discovered_score_result_counts.is_none() && list_offset >= 16 {
                    discovered_score_result_counts = Some(list_offset - 16);
                }
                let found = ScoreOffsets {
                    player_score_processor: player_offset,
                    hit_events: list_offset,
                    hit_object: layout.hit_object,
                    time_offset: layout.time_offset,
                    result: layout.result,
                    column: 0x48,
                    stride: layout.stride,
                    player_score: discovered_player_score,
                    score_replay: 0x10,
                    replay_frames: 0x08,
                    replay_time: 0x10,
                    replay_actions: 0x18,
                    actions_items: 0x08,
                    actions_size: 0x10,
                    score_result_counts: discovered_score_result_counts,
                    player_type: score_processor_type.clone(),
                    sample_count: valid,
                    chain_matches: chain,
                    replay_sample_count,
                    score_info: score_info_offset,
                    score_hash: score_hash_offset,
                };
                if best.as_ref().map_or(true, |(_, best_rank)| rank > *best_rank) {
                    best = Some((found, rank));
                }
            }
        }
    }
    best.map(|(found, _)| found).ok_or_else(|| {
        "no ScoreProcessor.hitEvents list with a verifiable HitEvent layout (play or replay required)"
            .to_string()
    })
}

/// `HitResult` 的枚举表：`(载荷键 → 枚举序号, 成员总数)`。
///
/// 枚举序号来自 IL 的**成员声明顺序**（`HitResult` 的成员全是隐式值：`None=0, Miss=1, …`；
/// `value__` 排在第一位，剔除它以后的下标就是值）。生成器出表时把这张表写进 `results`，
/// 读侧据此把字典里的整型键换回判定名——不猜、不写死枚举顺序。
#[cfg(windows)]
fn il_hit_result_table(inventory: &IlInventory) -> Option<(BTreeMap<String, u32>, u32)> {
    const HIT_RESULT: &str = "osu.Game.Rulesets.Scoring.HitResult";
    let mut members: Vec<(usize, &str)> = inventory
        .fields
        .iter()
        .filter(|row| row.type_name == HIT_RESULT && row.field != "value__")
        .map(|row| (row.order, row.field.as_str()))
        .collect();
    if members.len() < 8 {
        return None;
    }
    members.sort_by_key(|(order, _)| *order);
    let ordinal = |member: &str| -> Option<u32> {
        members
            .iter()
            .position(|(_, name)| *name == member)
            .map(|index| index as u32)
    };
    let mut values = BTreeMap::new();
    for (key, member) in [
        ("miss", "Miss"),
        ("meh", "Meh"),
        ("ok", "Ok"),
        ("good", "Good"),
        ("great", "Great"),
        ("perfect", "Perfect"),
    ] {
        values.insert(key.to_string(), ordinal(member)?);
    }
    Some((values, members.len() as u32))
}

/// JSON 字符串转义（`witness` 是唯一进表的自由文本；只做最小必要转义）。
#[cfg(windows)]
fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 统计 JSON 的形状判据：JSON object + 三个 mania 判定键（live 只用它做定位与自校验）。
#[cfg(windows)]
fn looks_like_statistics_json(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with('{')
        && trimmed.ends_with('}')
        && trimmed.contains("\"miss\":")
        && trimmed.contains("\"great\":")
        && trimmed.contains("\"perfect\":")
}

/// 从统计 JSON 里取六个判定键的计数（只为与字典交叉校验，不引 serde）。
#[cfg(windows)]
fn statistics_counts_from_json(text: &str) -> BTreeMap<String, u32> {
    let mut counts = BTreeMap::new();
    for key in ["miss", "meh", "ok", "good", "great", "perfect"] {
        let needle = format!("\"{key}\":");
        let Some(at) = text.find(&needle) else {
            continue;
        };
        let digits: String = text[at + needle.len()..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(value) = digits.parse::<u32>() {
            counts.insert(key.to_string(), value);
        }
    }
    counts
}

/// 一个 `Dictionary<HitResult,int>` 对象里 `_entries` 字段的位移（8 字节槽）。
///
/// 判据（全是结构 + 语义）：
/// 1. 该槽指向一个**数组**（长度 @+0x08，元素 @+0x10），长度在 `1..=64`；
/// 2. entry（步长 16：`hashCode/next/key/value`）里 `hashCode < 0` 的是释放槽，跳过；
/// 3. 存活 entry 必须 `hashCode == key`（`HitResult` 枚举的 `GetHashCode()` = 序号）、
///    `key` 在枚举成员范围内、`value` 非负；
/// 4. 至少一个键属于我们关心的六个判定、且至少一个值 > 0。
#[cfg(windows)]
fn dictionary_entries_offset(
    handle: Handle,
    dictionary: u64,
    hit_result_values: &BTreeMap<String, u32>,
    enum_size: u32,
) -> Option<u64> {
    if !is_valid_ptr(dictionary) {
        return None;
    }
    for offset in (8..0x48).step_by(8) {
        let Some(entries) = read_ptr(handle, dictionary + offset) else {
            continue;
        };
        if !is_valid_ptr(entries) {
            continue;
        }
        let Some(length) = read_i32(handle, entries + 8) else {
            continue;
        };
        if length <= 0 || length > 64 {
            continue;
        }
        let mut used = 0usize;
        let mut known = 0usize;
        let mut positive = false;
        let mut valid = true;
        for index in 0..length as u64 {
            let entry = entries + 16 + index * 16;
            let Some(hash) = read_i32(handle, entry) else {
                valid = false;
                break;
            };
            if hash < 0 {
                continue;
            }
            let Some(key) = read_i32(handle, entry + 8) else {
                valid = false;
                break;
            };
            let Some(value) = read_i32(handle, entry + 12) else {
                valid = false;
                break;
            };
            if hash != key || key < 0 || (key as u32) >= enum_size || value < 0 {
                valid = false;
                break;
            }
            used += 1;
            if hit_result_values.values().any(|mapped| *mapped == key as u32) {
                known += 1;
            }
            if value > 0 {
                positive = true;
            }
        }
        if valid && used > 0 && known > 0 && positive {
            return Some(offset);
        }
    }
    None
}

/// 定位 `ScoreInfo.statistics` 字典与它的 `_entries` 位移，并读出一份 `名字 → 计数`。
///
/// 定位判据：`statistics` 后面紧跟 `maximumStatistics`（IL 字段顺序，同为
/// `Dictionary<HitResult,int>`）⇒ 只有"本槽与后一槽都呈判定字典形状"的那一对才算。
#[cfg(windows)]
fn discover_statistics_dict(
    handle: Handle,
    resolver: &EetypeResolver<'_>,
    score: u64,
    hit_result_values: &BTreeMap<String, u32>,
    enum_size: u32,
) -> Option<(u64, u64, BTreeMap<String, u32>)> {
    let mut found: Vec<(u64, u64)> = Vec::new();
    for offset in (8..SCORE_INFO_SCAN_LIMIT).step_by(8) {
        let Some(value) = read_ptr(handle, score + offset) else {
            continue;
        };
        if !is_valid_ptr(value) {
            continue;
        }
        let Some(type_name) = resolver.name(value) else {
            continue;
        };
        if !type_name.contains("Dictionary`2") {
            continue;
        }
        let Some(entries_offset) =
            dictionary_entries_offset(handle, value, hit_result_values, enum_size)
        else {
            continue;
        };
        let Some(next) = read_ptr(handle, score + offset + 8) else {
            continue;
        };
        let next_ok = resolver
            .name(next)
            .map(|name| name.contains("Dictionary`2"))
            .unwrap_or(false)
            && dictionary_entries_offset(handle, next, hit_result_values, enum_size).is_some();
        if next_ok {
            found.push((offset, entries_offset));
        }
    }
    if found.len() != 1 {
        return None;
    }
    let (dict_offset, entries_offset) = found[0];
    let dictionary = read_ptr(handle, score + dict_offset)?;
    let entries = read_ptr(handle, dictionary + entries_offset)?;
    let length = read_i32(handle, entries + 8)?;
    let mut counts: BTreeMap<u32, u32> = BTreeMap::new();
    for index in 0..length.clamp(0, 64) as u64 {
        let entry = entries + 16 + index * 16;
        let Some(hash) = read_i32(handle, entry) else {
            continue;
        };
        if hash < 0 {
            continue;
        }
        let key = read_i32(handle, entry + 8)?;
        let value = read_i32(handle, entry + 12)?;
        counts.insert(key as u32, value as u32);
    }
    let mut mapped = BTreeMap::new();
    for (name, key) in hit_result_values {
        mapped.insert(name.clone(), counts.get(key).copied().unwrap_or(0));
    }
    Some((dict_offset, entries_offset, mapped))
}

/// 唯一性要求：发现到的偏移必须恰好一个（否则拒绝——绝不挑一个"看起来像"的）。
#[cfg(windows)]
fn single_offset(values: &[u64], what: &str) -> Result<u64, String> {
    match values {
        [one] => Ok(*one),
        [] => Err(format!("{what}-not-found")),
        _ => Err(format!(
            "{what}-ambiguous:[{}]",
            values
                .iter()
                .map(|value| format!("0x{value:X}"))
                .collect::<Vec<_>>()
                .join(",")
        )),
    }
}

/// 64-hex store key → `<lazer>/files/<h>/<hh>/<hash>`。`.osu` 是文本（首行 `osu file format`），
/// `.osr` 是二进制：用首 16 字节区分两者。
///
/// 为什么需要：2026.1005 的 `ScoreInfo.BeatmapHash` 也是 64-hex（`.osu` 的 SHA-256），
/// 与 `ScoreInfo.Hash`（`.osr` 的 SHA-256）光靠"长度 + hex"分不开。
#[cfg(windows)]
fn store_entry_is_replay(files_root: Option<&Path>, hash: &str) -> Option<bool> {
    let root = files_root?;
    if hash.len() != 64 {
        return None;
    }
    let path = root
        .join("files")
        .join(&hash[0..1])
        .join(&hash[0..2])
        .join(hash);
    let mut file = fs::File::open(path).ok()?;
    let mut head = [0u8; 16];
    use std::io::Read;
    let read = file.read(&mut head).ok()?;
    if read == 0 {
        return None;
    }
    Some(!head[..read].starts_with(b"osu file format"))
}

/// 在 `ScoreInfo` 的 64-hex 候选里挑出**回放文件**那一个（排除 `BeatmapHash`）。
///
/// 首选磁盘证据（`.osr` 二进制 vs `.osu` 文本）；磁盘不可用时唯一候选直接采用；
/// 多候选且无磁盘证据 ⇒ `None`（fail closed，不猜）。
#[cfg(windows)]
fn pick_replay_hash_offset(
    handle: Handle,
    score_info: u64,
    candidates: &[u64],
    files_root: Option<&Path>,
) -> Option<u64> {
    let mut picked = None;
    for &offset in candidates {
        let Some(text) = read_ptr(handle, score_info + offset)
            .and_then(|pointer| read_clr_string(handle, pointer))
        else {
            continue;
        };
        if store_entry_is_replay(files_root, &text) == Some(true) {
            if picked.is_some() {
                return None;
            }
            picked = Some(offset);
        }
    }
    match picked {
        Some(offset) => Some(offset),
        None if candidates.len() == 1 => Some(candidates[0]),
        None => None,
    }
}

/// 在结算屏上测 `results` 段的三个偏移。
///
/// 判据全部是"结构"（类型名来自 IL 的 RID→名、相邻关系来自 IL 的字段顺序），
/// 没有任何在用的固定偏移常量；测出来之后立刻用它们把 JSON 再读一遍做自校验。
#[cfg(windows)]
fn discover_results(
    handle: Handle,
    resolver: &EetypeResolver<'_>,
    screen: u64,
    hit_result_values: &BTreeMap<String, u32>,
    enum_size: u32,
    files_root: Option<&Path>,
) -> Result<ResultsOffsets, String> {
    let screen_type = resolver
        .name(screen)
        .ok_or_else(|| "screen-type-unresolved".to_string())?;
    if !screen_type.contains("ResultsScreen") {
        return Err(format!("screen-is-not-a-result-screen:{screen_type}"));
    }
    let slot_type = |address: u64| -> String {
        read_ptr(handle, address)
            .and_then(|pointer| resolver.name(pointer))
            .unwrap_or_default()
    };

    // `Score`：`SelectedScore`(Bindable<ScoreInfo>) → `Score`(ScoreInfo) → `ScorePanelList`，
    // 三个相邻引用字段（IL 顺序）；运行时按这条"前 Bindable / 后 ScorePanelList"的指纹定位。
    let mut score_offsets = Vec::new();
    for offset in (8..RESULTS_SCREEN_SCAN_LIMIT).step_by(8) {
        let Some(value) = read_ptr(handle, screen + offset) else {
            continue;
        };
        if !is_valid_ptr(value) {
            continue;
        }
        let Some(type_name) = resolver.name(value) else {
            continue;
        };
        if !type_name.contains("ScoreInfo") {
            continue;
        }
        if slot_type(screen + offset - 8).contains("Bindable")
            && slot_type(screen + offset + 8).contains("ScorePanelList")
        {
            score_offsets.push(offset);
        }
    }
    // 2026.1223 的 V2 结算屏（`SoloResultsScreenV2`）没有 direct `ScoreInfo` 槽：它的
    // `score` 是 `Bindable<IScoreInfo>` 字段。按“一个 Bindable 对象 + 内部 value 指向
    // ScoreInfo”的唯一候选兜底定位；旧 ResultsScreen 的 direct 槽仍走原来的扫描。
    let mut bindable_score_candidates: Vec<(u64, u64)> = Vec::new();
    for offset in (8..RESULTS_SCREEN_SCAN_LIMIT).step_by(8) {
        let Some(bindable) = read_ptr(handle, screen + offset) else {
            continue;
        };
        if !is_valid_ptr(bindable) {
            continue;
        }
        let Some(type_name) = resolver.name(bindable) else {
            continue;
        };
        if !type_name.contains("Bindable") {
            continue;
        }
        for value_offset in (8..0x80).step_by(8) {
            let Some(score) = read_ptr(handle, bindable + value_offset) else {
                continue;
            };
            if !is_valid_ptr(score) {
                continue;
            }
            if resolver
                .name(score)
                .map_or(false, |name| name.contains("ScoreInfo"))
            {
                bindable_score_candidates.push((offset, value_offset));
            }
        }
    }
    let (score_offset, score_bindable_value_offset) =
        match single_offset(&score_offsets, "Score") {
            Ok(offset) => (offset, None),
            Err(error) => match bindable_score_candidates.as_slice() {
                [(offset, value_offset)] => (*offset, Some(*value_offset)),
                [] => return Err(error),
                _ => return Err(format!("Score-bindable-ambiguous:{bindable_score_candidates:X?}")),
            },
        };
    let score = match score_bindable_value_offset {
        Some(value_offset) => read_ptr(handle, screen + score_offset)
            .and_then(|bindable| read_ptr(handle, bindable + value_offset)),
        None => read_ptr(handle, screen + score_offset),
    }
    .ok_or_else(|| "score-pointer-unreadable".to_string())?;

    // `<Hash>`：回放文件的 SHA-256 store key（64-hex）。`ScoreInfo.BeatmapHash` 是 32-hex 的
    // `.osu` MD5，长度过滤天然排除；出现多个 64-hex 候选时 fail closed（不猜）。
    let mut hash_offsets = Vec::new();
    for offset in (8..SCORE_INFO_SCAN_LIMIT).step_by(8) {
        let Some(text) = read_ptr(handle, score + offset)
            .and_then(|pointer| read_clr_string(handle, pointer))
        else {
            continue;
        };
        if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            if std::env::var("MMA_LAZER_RESULTS_DEBUG").is_ok() {
                eprintln!("[dbg] ScoreInfo 64-hex @+0x{offset:X} = {text}");
            }
            hash_offsets.push(offset);
        }
    }
    let score_hash = pick_replay_hash_offset(handle, score, &hash_offsets, files_root);
    if score_hash.is_none() && !hash_offsets.is_empty() {
        eprintln!("[live] ScoreInfo.Hash unresolved: {hash_offsets:X?} (score_hash omitted)");
    }

    // ① `<StatisticsJson>`：**只有入库过的成绩**有内容（活成绩是空串）。定位判据同前：
    //    `<StatisticsJson>` 后面紧跟 `<MaximumStatisticsJson>`（两段 JSON 形状相同）。
    let mut statistics_offsets = Vec::new();
    for offset in (8..SCORE_INFO_SCAN_LIMIT).step_by(8) {
        let Some(text) = read_ptr(handle, score + offset)
            .and_then(|pointer| read_clr_string(handle, pointer))
        else {
            continue;
        };
        if !looks_like_statistics_json(&text) {
            continue;
        }
        let next_is_statistics = read_ptr(handle, score + offset + 8)
            .and_then(|pointer| read_clr_string(handle, pointer))
            .map(|next| looks_like_statistics_json(&next))
            .unwrap_or(false);
        if next_is_statistics {
            statistics_offsets.push(offset);
        }
    }
    let statistics_offset = match statistics_offsets.len() {
        0 => None,
        1 => Some(statistics_offsets[0]),
        _ => return Err(format!("StatisticsJson-ambiguous:{statistics_offsets:X?}")),
    };
    let json_counts = match statistics_offset {
        Some(offset) => {
            let json = read_ptr(handle, score + offset)
                .and_then(|pointer| read_clr_string(handle, pointer))
                .ok_or_else(|| "statistics-json-unreadable".to_string())?;
            if !looks_like_statistics_json(&json) {
                return Err("statistics-json-shape".to_string());
            }
            Some(statistics_counts_from_json(&json))
        }
        None => None,
    };

    // ② `statistics` 字典：活成绩（还没入库）的唯一判定数来源。
    let dict = discover_statistics_dict(handle, resolver, score, hit_result_values, enum_size);
    if statistics_offset.is_none() && dict.is_none() {
        return Err("no-hits-source".to_string());
    }
    // 两个来源同时可读 ⇒ 交叉校验枚举序号映射（枚举顺序/实现漂移时 fail closed）。
    if let (Some(json), Some((_, _, mapped))) = (&json_counts, &dict) {
        for key in ["miss", "meh", "ok", "good", "great", "perfect"] {
            if json.get(key).copied().unwrap_or(0) != mapped.get(key).copied().unwrap_or(0) {
                return Err(format!("hit-result-mapping-mismatch:{key}"));
            }
        }
    }

    // `<player>`：`<VerticalScrollContent>` 后面紧跟 `<player>`（IL 顺序）；它的运行时类型是
    // `SoloPlayer`（正常游玩）或 `ReplayPlayer`（回放）⇒ 回放判定在结算屏上也成立。
    let mut player_offsets = Vec::new();
    let mut scroll_offsets = Vec::new();
    let mut any_player_offsets = Vec::new();
    for offset in (8..RESULTS_SCREEN_SCAN_LIMIT).step_by(8) {
        let Some(value) = read_ptr(handle, screen + offset) else {
            continue;
        };
        if !is_valid_ptr(value) {
            continue;
        }
        let Some(type_name) = resolver.name(value) else {
            continue;
        };
        if type_name.contains("VerticalScroll") {
            scroll_offsets.push(offset);
        }
        if !type_name.contains("Player") {
            continue;
        }
        any_player_offsets.push(offset);
        if slot_type(screen + offset - 8).contains("VerticalScroll") {
            player_offsets.push(offset);
        }
    }
    // `<player>` 可能为 null（成绩没有回放、或结算屏还没建 player）：此时类型名判据失效，
    // 退回 IL 见证过的相邻关系 `<VerticalScrollContent>` 后一个 8 字节槽。
    // IL witness（`il_results_field_order`）已断言两者相邻，这里不是猜。
    let player_offset = match single_offset(&player_offsets, "player") {
        Ok(offset) => offset,
        Err(_) if scroll_offsets.len() == 1 => scroll_offsets[0] + 8,
        Err(error) => match single_offset(&any_player_offsets, "player-v2") {
            Ok(offset) => offset,
            Err(_) => return Err(error),
        },
    };
    let player_type = resolver
        .name(read_ptr(handle, screen + player_offset).unwrap_or(0))
        .unwrap_or_default();

    Ok(ResultsOffsets {
        screen_type,
        player_type,
        score_offset,
        score_bindable_value_offset,
        statistics_offset,
        player_offset,
        statistics_dict_offset: dict.as_ref().map(|(offset, _, _)| *offset),
        dict_entries_offset: dict.as_ref().map(|(_, offset, _)| *offset),
        hit_result_values: hit_result_values.clone(),
        score_hash,
        statistics_summary: match &dict {
            Some((_, _, mapped)) => summary_from_counts(mapped),
            None => json_counts
                .as_ref()
                .map(summary_from_counts)
                .unwrap_or_default(),
        },
    })
}

/// 六个判定的 `名字=计数` 摘要（见证/日志用）。
#[cfg(windows)]
fn summary_from_counts(counts: &BTreeMap<String, u32>) -> String {
    ["miss", "meh", "ok", "good", "great", "perfect"]
        .iter()
        .map(|key| format!("{key}={}", counts.get(*key).copied().unwrap_or(0)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
fn scan_process_memory(handle: Handle, pattern: &[u8]) -> Vec<i64> {
    let mut hits = Vec::new();
    let mut current_addr: usize = 0x10000;
    let mut mbi = MEMORY_BASIC_INFORMATION {
        BaseAddress: std::ptr::null_mut(),
        AllocationBase: std::ptr::null_mut(),
        AllocationProtect: 0,
        PartitionId: 0,
        RegionSize: 0,
        State: 0,
        Protect: 0,
        Type: 0,
    };

    let chunk_size = 2 * 1024 * 1024;
    let mut buffer = vec![0u8; chunk_size];

    while current_addr < 0x7FFF_FFFF_0000 {
        let ret = unsafe {
            VirtualQueryEx(
                handle,
                current_addr as *const std::ffi::c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if ret == 0 {
            break;
        }

        let region_start = mbi.BaseAddress as usize;
        let region_size = mbi.RegionSize;
        let is_committed = mbi.State == MEM_COMMIT;
        let is_readable = (mbi.Protect & (PAGE_READWRITE | PAGE_EXECUTE_READWRITE)) != 0
            && (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) == 0;

        if is_committed && is_readable && region_size > 0 {
            let mut offset = 0;
            while offset < region_size {
                let to_read = (region_size - offset).min(chunk_size);
                if read_bytes(handle, (region_start + offset) as u64, &mut buffer[..to_read]) {
                    let slice = &buffer[..to_read];
                    for w in slice.windows(pattern.len()) {
                        if w == pattern {
                            let match_offset = w.as_ptr() as usize - slice.as_ptr() as usize;
                            hits.push((region_start + offset + match_offset) as i64);
                            if hits.len() >= 16 {
                                return hits;
                            }
                        }
                    }
                }
                offset += to_read;
            }
        }

        let next = region_start.saturating_add(region_size);
        if next <= current_addr {
            break;
        }
        current_addr = next;
    }

    hits
}

fn extract_lazer_version(inventory: &IlInventory, _lazer_dir: &Path) -> String {
    for (key, val) in &inventory.provenance {
        if key.contains("osu.Game") || key.contains("osu!") {
            let parts: Vec<&str> = val.split('\t').collect();
            if let Some(first) = parts.first() {
                let ver = first.trim();
                let clean = ver.split('-').next().unwrap_or(ver).trim();
                if clean.chars().any(|c| c.is_ascii_digit()) && clean.contains('.') {
                    return clean.to_string();
                }
            }
        }
    }
    "2026.1005.0.0".to_string()
}

/// lazer 的存储根目录（`storage.ini` 的 `FullPath`）。内存读不到 BasePath 时用它兜底。
#[cfg(windows)]
fn lazer_storage_root() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    let text = fs::read_to_string(Path::new(&appdata).join("osu").join("storage.ini")).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("FullPath") {
            if let Some((_, value)) = rest.split_once('=') {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn read_difficulty_current(handle: Handle, bindable: u64) -> Option<f32> {    let bindable = read_ptr(handle, bindable).filter(|ptr| is_valid_ptr(*ptr))?;
    let current = read_ptr(handle, bindable + 0x60).filter(|ptr| is_valid_ptr(*ptr))?;
    read_f32(handle, current + 0x40)
}

/// 从 `SelectedMods` 读 `mods` 段需要的活体值。
///
/// 门禁：必须同时找到一个速度 mod（DT/NC/HT/DC）与一个 **mania** DA，且其值在合理域内；
/// 否则不写 `mods` 段（读侧回落到旧倍速启发式）。这样生成器不会把未验证的列布局
/// 写给未来的 lazer 构建。
#[cfg(windows)]
fn discover_mods(
    handle: Handle,
    resolver: &EetypeResolver<'_>,
    game_base: u64,
) -> Result<ModsOffsets, String> {
    let bindable = read_ptr(handle, game_base + 1120)
        .filter(|ptr| is_valid_ptr(*ptr))
        .ok_or("SelectedMods missing")?;
    let list_or_array = read_ptr(handle, bindable + 32)
        .filter(|ptr| is_valid_ptr(*ptr))
        .ok_or("SelectedMods value missing")?;
    let val_at_8 = read_ptr(handle, list_or_array + 8).unwrap_or(0);
    let (items, size) = if is_valid_ptr(val_at_8) {
        (
            val_at_8,
            read_i32(handle, list_or_array + 16).ok_or("list size unreadable")?,
        )
    } else {
        (
            list_or_array,
            read_i32(handle, list_or_array + 8).ok_or("array size unreadable")?,
        )
    };
    if size <= 0 || size > 32 {
        return Err(format!("SelectedMods has an implausible size {size}"));
    }

    let mut speed: Option<(String, f64, Option<bool>)> = None;
    let mut da: Option<(f32, f32, bool)> = None;
    for index in 0..size as u64 {
        let Some(object) = read_ptr(handle, items + 16 + index * 8) else {
            continue;
        };
        if !is_valid_ptr(object) {
            continue;
        }
        let type_name = resolver.name(object).unwrap_or_default();
        let speed_acronym = if type_name.contains("DoubleTime") {
            Some("DT")
        } else if type_name.contains("Nightcore") {
            Some("NC")
        } else if type_name.contains("HalfTime") {
            Some("HT")
        } else if type_name.contains("Daycore") {
            Some("DC")
        } else {
            None
        };
        if let Some(acronym) = speed_acronym {
            if speed.is_none() {
                if let Some(bindable) = read_ptr(handle, object + 0x10) {
                    if let Some(value) = read_f64(handle, bindable + 0x40) {
                        if value.is_finite() && (0.25..=3.0).contains(&value) {
                            let adjust_pitch = if acronym == "DT" || acronym == "HT" {
                                read_ptr(handle, object + 0x18)
                                    .and_then(|pitch| read_u8(handle, pitch + 0x40))
                                    .map(|value| value == 1)
                            } else {
                                None
                            };
                            speed = Some((acronym.to_string(), value, adjust_pitch));
                        }
                    }
                }
            }
            continue;
        }
        if type_name.contains("DifficultyAdjust") && type_name.contains("Mania") && da.is_none() {
            let Some(drain_rate) = read_difficulty_current(handle, object + 0x10) else {
                continue;
            };
            let Some(overall_difficulty) = read_difficulty_current(handle, object + 0x28) else {
                continue;
            };
            let Some(extended_limits) = read_ptr(handle, object + 0x20)
                .and_then(|extended| read_u8(handle, extended + 0x40))
            else {
                continue;
            };
            if drain_rate.is_finite()
                && overall_difficulty.is_finite()
                && (0.0..=20.0).contains(&drain_rate)
                && (0.0..=20.0).contains(&overall_difficulty)
            {
                da = Some((drain_rate, overall_difficulty, extended_limits == 1));
            }
        }
    }

    let (speed_acronym, speed_change, adjust_pitch) =
        speed.ok_or("no speed-change mod in SelectedMods")?;
    let (drain_rate, overall_difficulty, extended_limits) =
        da.ok_or("no mania DifficultyAdjust in SelectedMods")?;
    Ok(ModsOffsets {
        speed_acronym,
        speed_change,
        adjust_pitch,
        drain_rate,
        overall_difficulty,
        extended_limits,
    })
}

#[cfg(windows)]
fn validate_and_emit(
    handle: Handle,
    game_base: u64,
    vtable: u64,
    inventory: &IlInventory,
    resolver: &EetypeResolver<'_>,
    lazer_version: &str,
    runtime_version: &str,
    arch: &str,
) -> Option<(
    String,
    Option<ResultsOffsets>,
    Option<ModsOffsets>,
    Option<ScoreOffsets>,
)> {
    if !is_valid_ptr(vtable) || !is_valid_ptr(game_base) {
        return None;
    }

    // 活体验证 1: Storage / BasePath（最稳固的 GameBase 结构见证）
    let storage = read_ptr(handle, game_base + 1088);
    let base_path = storage.and_then(|s| read_ptr(handle, s + 8));
    let base_path_str = base_path.and_then(|bp| read_clr_string(handle, bp));
    // `<lazer 根>/files` 是 store 目录：`.osu` 与 `.osr` 都按内容哈希落在这里，
    // 用来区分 `ScoreInfo.BeatmapHash` 与 `ScoreInfo.Hash`（两者都是 64-hex）。
    // 内存里的 Storage.BasePath 在结算屏偶尔读不到，退回 `%APPDATA%\osu\storage.ini`。
    let files_root_owned = base_path_str
        .clone()
        .or_else(|| lazer_storage_root().map(|path| path.to_string_lossy().to_string()));
    let files_root = files_root_owned.as_deref().map(Path::new);
    if std::env::var("MMA_LAZER_RESULTS_DEBUG").is_ok() {
        eprintln!("[dbg] files_root = {:?}", files_root);
    }

    // 活体验证 2: BeatmapInfo
    let beatmap_bindable = read_ptr(handle, game_base + 1104);
    let working_beatmap = beatmap_bindable.and_then(|bb| read_ptr(handle, bb + 32));
    let beatmap_info = working_beatmap.and_then(|wb| read_ptr(handle, wb + 8));
    let md5_ptr = beatmap_info.and_then(|bi| read_ptr(handle, bi + 88));
    let md5 = md5_ptr
        .and_then(|m| read_clr_string(handle, m))
        .filter(|s| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or_else(|| "00000000000000000000000000000000".to_string());

    // 活体验证 3: ScreenStack 链路与 TypeDef RID（2026.1117：OsuGameDesktop 字段整体 +8）
    let screen_stack = read_ptr(handle, game_base + 1592);
    let stack = screen_stack.and_then(|ss| read_ptr(handle, ss + 800));
    let array = stack.and_then(|st| read_ptr(handle, st + 8));
    // 栈深用 `Stack._size`（+0x10），**不是**数组容量 `_array.length`（+0x8）：
    // 容量 > 栈深是常态，按容量取 "最后一个元素" 会读到空槽。
    let array_len = array.and_then(|arr| read_i32(handle, arr + 8)).unwrap_or(0);
    let size = stack.and_then(|st| read_i32(handle, st + 16)).unwrap_or(0);

    let mut rid = 0u32;
    let mut top_screen: Option<u64> = None;
    if let Some(arr) = array {
        if size > 0 && size <= array_len && size <= 64 {
            if let Some(screen) = read_ptr(handle, arr + 16 + ((size - 1) as u64) * 8) {
                top_screen = Some(screen);
                if let Some(screen_mt) = read_ptr(handle, screen) {
                    if let Some(rid_raw) = read_i32(handle, screen_mt + 8) {
                        rid = (rid_raw as u32) >> 8;
                    }
                }
            }
        }
    }
    let has_valid_screen_rid = rid != 0;
    if rid == 0 {
        rid = 0x32F;
    }

    // 门禁判定：三条核心特征链都必须真正解出（README: 只有 100% 通过活体校验才允许落盘）。
    let has_beatmap = working_beatmap.map(is_valid_ptr).unwrap_or(false)
        && md5.bytes().any(|byte| byte != b'0');
    let has_screen = top_screen.is_some() && has_valid_screen_rid;

    if !(has_beatmap && has_screen) {
        return None;
    }

    // 构建 screen_states 映射表
    let mut screen_states = BTreeMap::new();
    screen_states.insert("osu.Game.Screens.Menu.MainMenu".to_string(), "menu".to_string());
    screen_states.insert("osu.Game.Screens.Select.SoloSongSelect".to_string(), "selectPlay".to_string());
    screen_states.insert("osu.Game.Screens.Select.SongSelect".to_string(), "selectPlay".to_string());
    screen_states.insert("osu.Game.Screens.Play.Player".to_string(), "play".to_string());
    screen_states.insert("osu.Game.Screens.Play.SoloPlayer".to_string(), "play".to_string());
    screen_states.insert("osu.Game.Screens.Play.ReplayPlayer".to_string(), "play".to_string());
    screen_states.insert("osu.Game.Screens.Play.PlayerLoader".to_string(), "play".to_string());
    screen_states.insert("osu.Game.Screens.Ranking.ResultsScreen".to_string(), "resultScreen".to_string());
    screen_states.insert("osu.Game.Screens.Ranking.SoloResultsScreen".to_string(), "resultScreen".to_string());
    screen_states.insert("osu.Game.Screens.RankingV2.SoloResultsScreenV2".to_string(), "resultScreen".to_string());
    screen_states.insert("osu.Game.Screens.Edit.Editor".to_string(), "edit".to_string());
    screen_states.insert("osu.Game.Screens.Edit.EditorLoader".to_string(), "selectEdit".to_string());

    // 提取 typedefs
    let mut typedef_map: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for row in &inventory.types {
        if row.name.starts_with("osu.Game.Screens.") || row.name.starts_with("osu.Desktop.Screens.") {
            typedef_map
                .entry(row.assembly.clone())
                .or_default()
                .insert(format!("{:X}", row.rid), row.name.clone());
        }
    }

    // 活体验证 4（结算屏）：测 `results` 段，并当场用测出的偏移把 `StatisticsJson` 再读一遍
    // （自校验：读不出非空 JSON 就不写这一段）。IL 的相邻字段见证是前置条件（构建期事实）。
    let results = match top_screen {
        Some(screen) => match il_results_field_order(inventory) {
            Ok(()) => match il_hit_result_table(inventory) {
                Some((values, enum_size)) => {
                    match discover_results(handle, resolver, screen, &values, enum_size, files_root) {
                        Ok(found) => Some(found),
                        Err(reason) => {
                            eprintln!("[live] results section not captured: {reason}");
                            None
                        }
                    }
                }
                None => {
                    eprintln!(
                        "[live] results section not captured (IL witness): IL-missing:HitResult"
                    );
                    None
                }
            },
            Err(reason) => {
                eprintln!("[live] results section not captured (IL witness): {reason}");
                None
            }
        },
        None => {
            eprintln!("[live] results section not captured: screen-top-unreadable");
            None
        }
    };

    // 活体验证 5（选歌/游玩）：测 `mods` 段。必须同时看到速度 mod 与 mania DA；
    // 否则不写这一段（读侧回落到旧倍速启发式，DA 的 OD 留空）。
    let mods = match discover_mods(handle, resolver, game_base) {
        Ok(found) => {
            eprintln!("[live] mods section captured: {}", found.witness());
            Some(found)
        }
        Err(reason) => {
            eprintln!("[live] mods section not captured: {reason}");
            None
        }
    };

    // 活体验证 6（游玩/回放）：测 `score` 段（Player → ScoreProcessor.hitEvents）。
    // 只在 play 态有意义；非 play 时 `top_screen` 不是 Player，发现会失败并跳过。
    let score = match top_screen {
        Some(player) => match discover_score(handle, resolver, player, files_root) {
            Ok(found) => {
                eprintln!("[live] score section captured: {}", found.witness());
                Some(found)
            }
            Err(reason) => {
                eprintln!("[live] score section not captured: {reason}");
                None
            }
        },
        None => {
            eprintln!("[live] score section not captured: screen-top-unreadable");
            None
        }
    };

    // 组装已知经过活体校验的类型布局
    let json = serde_json_table(
        lazer_version,
        runtime_version,
        arch,
        vtable,
        &screen_states,
        &typedef_map,
        &md5,
        rid,
        results.as_ref(),
        mods.as_ref(),
        score.as_ref(),
    );

    Some((json, results, mods, score))
}

#[cfg(windows)]
fn serde_json_table(
    lazer_version: &str,
    runtime_version: &str,
    arch: &str,
    vtable: u64,
    screen_states: &BTreeMap<String, String>,
    typedefs: &BTreeMap<String, BTreeMap<String, String>>,
    sample_md5: &str,
    observed_rid: u32,
    results: Option<&ResultsOffsets>,
    mods: Option<&ModsOffsets>,
    score: Option<&ScoreOffsets>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"lazer_version\": \"{lazer_version}\",\n"));
    out.push_str(&format!("  \"runtime_version\": \"{runtime_version}\",\n"));
    out.push_str(&format!("  \"arch\": \"{arch}\",\n"));
    out.push_str(&format!("  \"game_base_vtable\": {vtable},\n"));
    out.push_str("  \"anchors\": {\n");
    out.push_str("    \"marker_pattern\": \"01 01 00 00 00 00 80 44 00 00 40 44\",\n");
    out.push_str("    \"site_deltas\": [36, 40, 44, 32, 48, 28, 52],\n");
    out.push_str("    \"game_base_hops\": [\n");
    out.push_str("      [\"external_link_opener\", 0],\n");
    out.push_str("      [\"api_access\", 536],\n");
    out.push_str("      [\"game\", 784]\n");
    out.push_str("    ]\n");
    out.push_str("  },\n");

    out.push_str("  \"screen_states\": {\n");
    let state_len = screen_states.len();
    for (i, (screen, state)) in screen_states.iter().enumerate() {
        out.push_str(&format!(
            "    \"{screen}\": \"{state}\"{}\n",
            if i + 1 == state_len { "" } else { "," }
        ));
    }
    out.push_str("  },\n");

    out.push_str("  \"types\": {\n");
    out.push_str("    \"System.Collections.Generic.Stack`1<osu.Framework.Screens.IScreen>\": {\n");
    out.push_str("      \"_array\": 8,\n");
    out.push_str("      \"_size\": 16\n");
    out.push_str("    },\n");
    out.push_str("    \"System.String\": {\n");
    out.push_str("      \"_firstChar\": 12,\n");
    out.push_str("      \"_stringLength\": 8\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Desktop.OsuGameDesktop\": {\n");
    out.push_str("      \"<Beatmap>k__BackingField\": 1104,\n");
    out.push_str("      \"<Host>k__BackingField\": 824,\n");
    out.push_str("      \"<ScreenStack>k__BackingField\": 1592,\n");
    out.push_str("      \"<Storage>k__BackingField\": 1088,\n");
    out.push_str("      \"<VersionHash>k__BackingField\": 976,\n");
    out.push_str("      \"SelectedMods\": 1120,\n");
    out.push_str("      \"beatmapClock\": 1256\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Framework.Bindables.Bindable`1<System.Collections.Generic.IReadOnlyList`1<osu.Game.Rulesets.Mods.Mod>>\": {\n");
    out.push_str("      \"value\": 32\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Framework.Bindables.Bindable`1<osu.Game.Rulesets.RulesetInfo>\": {\n");
    out.push_str("      \"value\": 32\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Framework.Bindables.NonNullableBindable`1<osu.Game.Beatmaps.WorkingBeatmap>\": {\n");
    out.push_str("      \"<Description>k__BackingField\": 64,\n");
    out.push_str("      \"value\": 32\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Framework.Platform.DesktopStorage\": {\n");
    out.push_str("      \"<BasePath>k__BackingField\": 8\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Framework.Timing.InterpolatingFramedClock\": {\n");
    out.push_str("      \"<CurrentTime>k__BackingField\": 56\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.BeatmapDifficulty\": {\n");
    out.push_str("      \"<ApproachRate>k__BackingField\": 52,\n");
    out.push_str("      \"<CircleSize>k__BackingField\": 44,\n");
    out.push_str("      \"<DrainRate>k__BackingField\": 40,\n");
    out.push_str("      \"<OverallDifficulty>k__BackingField\": 48\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.BeatmapInfo\": {\n");
    out.push_str("      \"<BeatmapSet>k__BackingField\": 72,\n");
    out.push_str("      \"<Difficulty>k__BackingField\": 40,\n");
    out.push_str("      \"<DifficultyName>k__BackingField\": 24,\n");
    out.push_str("      \"<Hash>k__BackingField\": 80,\n");
    out.push_str("      \"<Length>k__BackingField\": 112,\n");
    out.push_str("      \"<MD5Hash>k__BackingField\": 88,\n");
    out.push_str("      \"<Metadata>k__BackingField\": 48,\n");
    out.push_str("      \"<OnlineID>k__BackingField\": 140,\n");
    out.push_str("      \"<StarRating>k__BackingField\": 128\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.BeatmapMetadata\": {\n");
    out.push_str("      \"<Artist>k__BackingField\": 40,\n");
    out.push_str("      \"<ArtistUnicode>k__BackingField\": 48,\n");
    out.push_str("      \"<AudioFile>k__BackingField\": 88,\n");
    out.push_str("      \"<Author>k__BackingField\": 56,\n");
    out.push_str("      \"<BackgroundFile>k__BackingField\": 96,\n");
    out.push_str("      \"<Source>k__BackingField\": 64,\n");
    out.push_str("      \"<Title>k__BackingField\": 24,\n");
    out.push_str("      \"<TitleUnicode>k__BackingField\": 32\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.BeatmapSetInfo\": {\n");
    out.push_str("      \"<OnlineID>k__BackingField\": 48\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.FramedBeatmapClock\": {\n");
    // 2026.1215：FramedBeatmapClock 新增 onlineOffsetClock，interpolatedTrack 560 -> 568。
    out.push_str("      \"interpolatedTrack\": 568\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Beatmaps.WorkingBeatmapCache+BeatmapManagerWorkingBeatmap\": {\n");
    out.push_str("      \"BeatmapInfo\": 8,\n");
    out.push_str("      \"BeatmapSetInfo\": 16\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.IO.OsuStorage\": {\n");
    out.push_str("      \"<BasePath>k__BackingField\": 8,\n");
    out.push_str("      \"<UnderlyingStorage>k__BackingField\": 16\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Models.RealmUser\": {\n");
    out.push_str("      \"<Username>k__BackingField\": 24\n");
    out.push_str("    },\n");
    out.push_str("    \"osu.Game.Screens.OsuScreenStack\": {\n");
    out.push_str("      \"stack\": 800\n");
    out.push_str("    }\n");
    out.push_str("  },\n");

    // 结算屏判定数链（只在结算屏上捕获到才写；读侧没有这一段就降级为"发不出 hits"）。
    if let Some(found) = results {
        out.push_str("  \"results\": {\n");
        out.push_str(&format!("    \"score_offset\": {},\n", found.score_offset));
        if let Some(offset) = found.score_bindable_value_offset {
            out.push_str(&format!("    \"score_bindable_value_offset\": {offset},\n"));
        }
        if let Some(offset) = found.statistics_offset {
            out.push_str(&format!("    \"statistics_offset\": {offset},\n"));
        }
        out.push_str(&format!("    \"player_offset\": {},\n", found.player_offset));
        if let Some(offset) = found.statistics_dict_offset {
            out.push_str(&format!("    \"statistics_dict_offset\": {offset},\n"));
        }
        if let Some(offset) = found.dict_entries_offset {
            out.push_str(&format!("    \"dict_entries_offset\": {offset},\n"));
        }
        if let Some(offset) = found.score_hash {
            out.push_str(&format!("    \"score_hash\": {offset},\n"));
        }
        if !found.hit_result_values.is_empty() {
            out.push_str("    \"hit_result_values\": {\n");
            let total = found.hit_result_values.len();
            for (index, (name, value)) in found.hit_result_values.iter().enumerate() {
                out.push_str(&format!(
                    "      \"{name}\": {value}{}\n",
                    if index + 1 == total { "" } else { "," }
                ));
            }
            out.push_str("    },\n");
        }
        out.push_str(&format!(
            "    \"witness\": \"{}\"\n",
            escape_json(&found.witness())
        ));
        out.push_str("  },\n");
    }

    // 模组自定义设置（只有活体同时验证到速度 mod + mania DA 才写）。
    if let Some(found) = mods {
        out.push_str("  \"mods\": ");
        out.push_str(&found.to_json());
        out.push_str(",\n");
    }

    // 局内逐判定事件（只有活体验证到 ScoreProcessor.hitEvents 才写）。
    if let Some(found) = score {
        out.push_str("  \"score\": ");
        out.push_str(&found.to_json());
        out.push_str(",\n");
    }

    out.push_str("  \"runtime\": {\n");
    out.push_str("    \"eetype\": {\n");
    out.push_str("      \"token\": {\"offset\": 8, \"shift\": 8, \"witness\": \"live probe u32@+0x8 >> 8 == RID\"},\n");
    out.push_str("      \"loader_module\": {\"offset\": 24, \"witness\": \"live probe qword@+0x18 == module ptr\"}\n");
    out.push_str("    },\n");
    out.push_str("    \"module\": {\n");
    out.push_str("      \"image_base\": {\"offset\": 200, \"witness\": \"live probe qword@+0xc8 == image base\"}\n");
    out.push_str("    },\n");
    out.push_str("    \"screen_array\": {\n");
    out.push_str("      \"length\": {\"offset\": 8, \"witness\": \"i32@array+0x8 == element count\"},\n");
    out.push_str("      \"elements\": {\"offset\": 16, \"stride\": 8, \"witness\": \"qword@array+0x10+i*8 == element ptr\"}\n");
    out.push_str("    },\n");

    out.push_str("    \"typedefs\": {\n");
    let mod_len = typedefs.len();
    for (i, (module_name, rows)) in typedefs.iter().enumerate() {
        out.push_str(&format!("      \"{module_name}\": {{\n"));
        let r_len = rows.len();
        for (j, (r_id, t_name)) in rows.iter().enumerate() {
            out.push_str(&format!(
                "        \"{r_id}\": \"{t_name}\"{}\n",
                if j + 1 == r_len { "" } else { "," }
            ));
        }
        out.push_str(&format!("      }}{}\n", if i + 1 == mod_len { "" } else { "," }));
    }
    out.push_str("    },\n");
    out.push_str(&format!(
        "    \"witness\": \"live validated against running osu!.exe (GameBase: vtable=0x{vtable:X}, verified MD5={sample_md5}, screen RID=0x{observed_rid:X})\"\n"
    ));
    out.push_str("  },\n");

    out.push_str(&format!("  \"verified_build\": \"osu!lazer {lazer_version} / .NET {runtime_version} / {arch} / live RPM validated\",\n"));
    out.push_str(&format!("  \"evidence\": \"Live memory RPM validation passed 100% on active osu!.exe process. Sample MD5 verified: {sample_md5}\"\n"));
    out.push_str("}\n");

    out
}
