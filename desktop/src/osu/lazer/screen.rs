use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::osu::model::OBSERVED_STATE_NAMES;
use crate::osu::offsets::{LookupError, OffsetTable};
use super::fields::{screen_state_for, GAME_TYPE_ANY, SCREEN_STACK_MAX};
use super::resolve::plausible_ptr;
use super::source::{field_addr, read_i32, read_ptr_field, read_u32, read_u64, Source};
use super::types::{ChainAddrs, Resolved};

pub(crate) type TypedefCache = HashMap<(u64, u32), String>;

thread_local! {
    static ACTIVE_TYPEDEF_CACHE: RefCell<Option<Arc<Mutex<TypedefCache>>>> = const { RefCell::new(None) };
}

/// 在当前线程作用域内启用会话级 PE TypeDef 缓存（不污染测试与其他会话）。
pub(crate) fn with_typedef_cache<R>(cache: &Arc<Mutex<TypedefCache>>, f: impl FnOnce() -> R) -> R {
    struct ResetGuard(Option<Arc<Mutex<TypedefCache>>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            ACTIVE_TYPEDEF_CACHE.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }
    let previous = ACTIVE_TYPEDEF_CACHE.with(|slot| slot.borrow_mut().replace(Arc::clone(cache)));
    let _guard = ResetGuard(previous);
    f()
}

fn cached_typedef_lookup(source: &dyn Source, image_base: u64, rid: u32) -> Option<String> {
    let active = ACTIVE_TYPEDEF_CACHE.with(|slot| slot.borrow().clone());
    if let Some(cache) = &active {
        if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(image_base, rid)) {
            return Some(hit.clone());
        }
    }
    let resolved = read_pe_typedef_name(source, image_base, rid)?;
    if let Some(cache) = &active {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((image_base, rid), resolved.clone());
    }
    Some(resolved)
}

/// 一次 EEType→类型名 解析的全部中间读数。
#[derive(Clone, Debug, Default)]
pub struct EetypeRead {
    pub object: u64,
    pub method_table: u64,
    pub rid: u32,
    pub module: u64,
    pub image_base: u64,
    pub module_name: Option<String>,
    pub type_name: Option<String>,
}

impl EetypeRead {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "object": format!("0x{:016X}", self.object),
            "method_table": format!("0x{:016X}", self.method_table),
            "rid": self.rid,
            "module": format!("0x{:016X}", self.module),
            "image_base": format!("0x{:016X}", self.image_base),
            "module_name": self.module_name,
            "type_name": self.type_name,
        })
    }
}

pub fn read_eetype(
    source: &dyn Source,
    table: &OffsetTable,
    object: u64,
    modules: &[(u64, String)],
) -> Result<EetypeRead, String> {
    let mut read = read_eetype_identity(source, table, object)?;
    let image_base_entry = table
        .runtime_entry("module", "image_base")
        .ok_or_else(|| "offsets-missing-runtime:module.image_base".to_string())?;

    // Windows identifies the loader module by its mapped PE image.
    let image_addr =
        field_addr(read.module, image_base_entry.offset).ok_or_else(|| "image-base-implausible".to_string())?;
    read.image_base = read_u64(source, image_addr).ok_or_else(|| "read-image-base".to_string())?;
    if !plausible_ptr(read.image_base) {
        return Err("image-base-implausible".to_string());
    }
    let module_name = modules
        .iter()
        .find(|(base, _)| *base == read.image_base)
        .map(|(_, name)| name.clone())
        .ok_or_else(|| format!("module-unresolved:0x{:016X}", read.image_base))?;
    let type_name = match table.runtime_type_name(&module_name, read.rid) {
        Some(name) => name.to_string(),
        None => cached_typedef_lookup(source, read.image_base, read.rid)
            .ok_or_else(|| format!("type-unresolved:{module_name}#{:X}", read.rid))?,
    };
    read.module_name = Some(module_name);
    read.type_name = Some(type_name);
    Ok(read)
}

pub(crate) fn read_eetype_identity(
    source: &dyn Source,
    table: &OffsetTable,
    object: u64,
) -> Result<EetypeRead, String> {
    let token = table
        .runtime_entry("eetype", "token")
        .ok_or_else(|| "offsets-missing-runtime:eetype.token".to_string())?;
    if token.shift > 24 {
        return Err("token-domain".to_string());
    }
    let loader_module = table
        .runtime_entry("eetype", "loader_module")
        .ok_or_else(|| "offsets-missing-runtime:eetype.loader_module".to_string())?;
    let method_table = read_u64(source, object).ok_or_else(|| "read-methodtable".to_string())?;
    if !plausible_ptr(method_table) {
        return Err("methodtable-implausible".to_string());
    }
    let token_addr = field_addr(method_table, token.offset).ok_or_else(|| "token-domain".to_string())?;
    let rid = read_u32(source, token_addr).ok_or_else(|| "read-token".to_string())? >> token.shift;
    if rid == 0 {
        return Err("token-domain".to_string());
    }
    let module_addr = field_addr(method_table, loader_module.offset)
        .ok_or_else(|| "module-implausible".to_string())?;
    let module = read_u64(source, module_addr).ok_or_else(|| "read-loader-module".to_string())?;
    if !plausible_ptr(module) {
        return Err("module-implausible".to_string());
    }
    Ok(EetypeRead { object, method_table, rid, module, ..EetypeRead::default() })
}

/// 直接从已加载 PE 模块的 CLI 元数据表解析 TypeDef 名字。
///
/// 当偏移表未收录特定类型（例如具体规则集的 Mod 类）时，此函数作为自省回退，
/// 允许零表依赖解析任意托管对象类型名。
pub fn read_pe_typedef_name(source: &dyn Source, image_base: u64, rid: u32) -> Option<String> {
    if rid == 0 {
        return None;
    }
    // 1. DOS header -> e_lfanew
    let e_lfanew = super::source::read_u32(source, image_base + 0x3C)? as u64;
    if e_lfanew > 0x1000 {
        return None;
    }
    // 2. PE signature ("PE\0\0" = 0x00004550)
    let pe_sig = super::source::read_u32(source, image_base + e_lfanew)?;
    if pe_sig != 0x00004550 {
        return None;
    }
    // 3. Optional header magic (PE32: 0x10B, PE32+: 0x20B)
    let opt_magic = super::source::read_u16(source, image_base + e_lfanew + 24)?;
    let dir_offset: u64 = match opt_magic {
        0x20B => 112,
        0x10B => 96,
        _ => return None,
    };
    // 4. CLI Data Directory (目录项 14)
    let cli_dir_addr = image_base + e_lfanew + 24 + dir_offset + 14 * 8;
    let cli_rva = super::source::read_u32(source, cli_dir_addr)? as u64;
    if cli_rva == 0 {
        return None;
    }
    // 5. CLI Header: metadata RVA & size
    let cli_header = image_base + cli_rva;
    let metadata_rva = super::source::read_u32(source, cli_header + 8)? as u64;
    let metadata_size = super::source::read_u32(source, cli_header + 12)? as usize;
    if metadata_rva == 0 || metadata_size < 32 {
        return None;
    }
    let metadata_addr = image_base + metadata_rva;
    let bsjb = super::source::read_u32(source, metadata_addr)?;
    if bsjb != 0x424A5342 {
        return None;
    }
    // 6. Streams
    let v_len = super::source::read_u32(source, metadata_addr + 12)? as u64;
    let v_len_aligned = (v_len + 3) & !3;
    let streams_hdr = metadata_addr + 16 + v_len_aligned;
    let streams_count = super::source::read_u16(source, streams_hdr + 2)? as usize;
    if streams_count > 16 {
        return None;
    }
    let mut cursor = streams_hdr + 4;
    let mut tilde_stream: Option<(u64, u64)> = None;
    let mut strings_stream: Option<(u64, u64)> = None;
    for _ in 0..streams_count {
        let header = source.read(cursor, 8)?;
        let stream_offset = u32::from_le_bytes(header[0..4].try_into().ok()?) as u64;
        let stream_size = u32::from_le_bytes(header[4..8].try_into().ok()?) as u64;
        cursor += 8;
        let (name, raw_len) = read_cstr_prefix(source, cursor, 32)?;
        let padded_len = (raw_len + 3) & !3;
        cursor += padded_len as u64;
        if name == "#~" {
            tilde_stream = Some((stream_offset, stream_size));
        } else if name == "#Strings" {
            strings_stream = Some((stream_offset, stream_size));
        }
    }
    let (tilde_offset, _) = tilde_stream?;
    let (strings_offset, strings_size) = strings_stream?;

    let tilde_addr = metadata_addr + tilde_offset;
    let tilde_hdr = source.read(tilde_addr, 24)?;
    let heap_sizes = tilde_hdr[6];
    let string_index_size: usize = if (heap_sizes & 1) != 0 { 4 } else { 2 };
    let guid_index_size: usize = if (heap_sizes & 2) != 0 { 4 } else { 2 };

    let valid = u64::from_le_bytes(tilde_hdr[8..16].try_into().ok()?);
    if (valid & (1 << 2)) == 0 {
        return None;
    }

    let present_tables = valid.count_ones() as usize;
    let row_count_bytes = source.read(tilde_addr + 24, present_tables * 4)?;
    let mut row_counts = [0u64; 64];
    let mut idx = 0usize;
    for b in 0..64 {
        if (valid & (1 << b)) != 0 {
            let off = idx * 4;
            row_counts[b] = u32::from_le_bytes(row_count_bytes[off..off + 4].try_into().ok()?) as u64;
            idx += 1;
        }
    }
    let tables_cursor = tilde_addr + 24 + (present_tables * 4) as u64;

    let typedef_rows = row_counts[2];
    if (rid as u64) > typedef_rows {
        return None;
    }

    // Table 0 (Module)
    let module_row_size = 2 + string_index_size + 3 * guid_index_size;
    let table_0_offset = if (valid & (1 << 0)) != 0 {
        row_counts[0] as usize * module_row_size
    } else {
        0
    };

    // Table 1 (TypeRef)
    let max_res = row_counts[0].max(row_counts[0x1A]).max(row_counts[0x23]).max(row_counts[1]);
    let resolution_scope_size: usize = if max_res < (1 << 14) { 2 } else { 4 };
    let typeref_row_size = resolution_scope_size + 2 * string_index_size;
    let table_1_offset = if (valid & (1 << 1)) != 0 {
        row_counts[1] as usize * typeref_row_size
    } else {
        0
    };

    let typedef_table_addr = tables_cursor + (table_0_offset + table_1_offset) as u64;

    // Table 2 (TypeDef)
    let max_typedef_or_ref = row_counts[2].max(row_counts[1]).max(row_counts[0x1B]);
    let typedeforref_size: usize = if max_typedef_or_ref < (1 << 14) { 2 } else { 4 };
    let field_index_size: usize = if row_counts[4] < (1 << 16) { 2 } else { 4 };
    let method_index_size: usize = if row_counts[6] < (1 << 16) { 2 } else { 4 };

    let typedef_row_size = 4 + 2 * string_index_size + typedeforref_size + field_index_size + method_index_size;
    let target_row_addr = typedef_table_addr + ((rid - 1) as usize * typedef_row_size) as u64;

    let read_index = |addr: u64, size: usize| -> Option<u32> {
        if size == 4 {
            super::source::read_u32(source, addr)
        } else {
            super::source::read_u16(source, addr).map(|v| v as u32)
        }
    };

    let name_idx = read_index(target_row_addr + 4, string_index_size)? as u64;
    let ns_idx = read_index(target_row_addr + 4 + string_index_size as u64, string_index_size)? as u64;

    let read_string = |idx: u64| -> Option<String> {
        if idx >= strings_size {
            return None;
        }
        let max_len = (strings_size - idx).min(128) as usize;
        let (text, _) = read_cstr_prefix(source, metadata_addr + strings_offset + idx, max_len)?;
        Some(text)
    };

    let name = read_string(name_idx)?;
    let namespace = read_string(ns_idx).unwrap_or_default();
    if namespace.is_empty() {
        Some(name)
    } else {
        Some(format!("{namespace}.{name}"))
    }
}

/// 批量读取以 NUL 结尾的 UTF-8 元数据字符串（页边界整块失败时缩小至逐字节回退）。
fn read_cstr_prefix(source: &dyn Source, addr: u64, max_len: usize) -> Option<(String, usize)> {
    if max_len == 0 {
        return None;
    }
    if let Some(chunk) = source.read(addr, max_len) {
        let nul_pos = chunk.iter().position(|&b| b == 0);
        let len = nul_pos.unwrap_or(chunk.len());
        let consumed = nul_pos.map_or(chunk.len(), |pos| pos + 1);
        return Some((String::from_utf8_lossy(&chunk[..len]).to_string(), consumed));
    }
    let mut bytes = Vec::new();
    let mut consumed = 0usize;
    for i in 0..max_len {
        let b = super::source::read_u8(source, addr + i as u64)?;
        consumed += 1;
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    Some((String::from_utf8_lossy(&bytes).to_string(), consumed))
}

/// state.{name,number} 的读数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenState {
    pub number: i32,
    pub name: String,
    pub type_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenOutcome {
    Mapped(ScreenState),
    Unmapped(String),
    Unresolved(String),
}

pub fn read_screen_state(
    source: &dyn Source,
    table: &OffsetTable,
    game_base: u64,
    resolved: &Resolved,
    chain: &mut ChainAddrs,
    modules: &[(u64, String)],
) -> ScreenOutcome {
    let unresolved = ScreenOutcome::Unresolved;
    let element = match read_screen_top(source, table, game_base, resolved, chain) {
        Ok(element) => element,
        Err(reason) => return unresolved(reason),
    };
    let read = match read_eetype(source, table, element, modules) {
        Ok(read) => read,
        Err(reason) => {
            chain.screen_top_vtable = read_u64(source, element);
            return unresolved(reason);
        }
    };
    chain.screen_top_vtable = Some(read.method_table);
    chain.screen_top_module = Some(read.module);
    chain.screen_top_image_base = Some(read.image_base);
    let type_name = read.type_name.clone().unwrap_or_default();
    let mapped_state = table
        .screen_state_for(&type_name)
        .or_else(|| screen_state_for(&type_name));
    match mapped_state {
        Some(state) => match OBSERVED_STATE_NAMES
            .iter()
            .find(|(_, name)| *name == state)
            .map(|(number, _)| *number)
        {
            Some(number) => ScreenOutcome::Mapped(ScreenState {
                number,
                name: state.to_string(),
                type_name,
            }),
            None => unresolved(format!("state-not-in-observed-set:{state}")),
        },
        None => ScreenOutcome::Unmapped(type_name),
    }
}

pub(crate) fn read_screen_top(
    source: &dyn Source,
    table: &OffsetTable,
    game_base: u64,
    resolved: &Resolved,
    chain: &mut ChainAddrs,
) -> Result<u64, String> {
    let lookup = |offset: &Result<i64, LookupError>| {
        offset.clone().map_err(|error| format!("offsets-{error}"))
    };
    let stack_offset = lookup(&resolved.screen_stack)?;
    let list_offset = lookup(&resolved.screen_stack_list)?;
    let array_offset = lookup(&resolved.screen_stack_array)?;
    let size_offset = lookup(&resolved.screen_stack_size)?;
    chain.screen_stack = read_ptr_field(source, game_base, stack_offset);
    let screen_stack = chain.screen_stack.ok_or("read-<ScreenStack>")?;
    chain.screen_stack_list = read_ptr_field(source, screen_stack, list_offset);
    let stack = chain.screen_stack_list.ok_or("read-OsuScreenStack.stack")?;
    chain.screen_stack_array = read_ptr_field(source, stack, array_offset);
    let array = chain.screen_stack_array.ok_or("read-Stack._array")?;
    let array_entry = table.runtime_entry("screen_array", "elements")
        .ok_or("offsets-missing-runtime:screen_array.elements")?;
    let size_addr = field_addr(stack, size_offset).ok_or("read-Stack._size")?;
    let size = read_i32(source, size_addr).ok_or("read-Stack._size")?;
    if size <= 0 || size > SCREEN_STACK_MAX {
        return Err(format!("screen-stack-empty:{size}"));
    }
    let index = i64::from(size - 1);
    let stride = array_entry.stride.max(8);
    let element_addr = field_addr(array, array_entry.offset + index.saturating_mul(stride))
        .ok_or("element-address")?;
    let element = read_u64(source, element_addr).ok_or("read-screen-element")?;
    if !plausible_ptr(element) {
        return Err("screen-element-implausible".to_string());
    }
    chain.screen_top = Some(element);
    Ok(element)
}

pub fn runtime_probe(
    source: &dyn Source,
    table: &OffsetTable,
    game_base: u64,
    modules: &[(u64, String)],
) -> Result<String, String> {
    let read = read_eetype(source, table, game_base, modules)?;
    let name = read.type_name.clone().unwrap_or_default();
    if !GAME_TYPE_ANY.iter().any(|needle| name.contains(needle)) {
        return Err(format!(
            "`[gameBase]` (EEType 0x{:016X}) resolves to `{name}` in {}# {:X} — expected one of {:?}",
            read.method_table, read.module_name.as_deref().unwrap_or("<unknown>"), read.rid, GAME_TYPE_ANY
        ));
    }
    Ok(format!(
        "[gameBase] EEType 0x{:016X} -> {}# {:X} -> `{name}` (image base 0x{:016X})",
        read.method_table,
        read.module_name.as_deref().unwrap_or("<unknown>"),
        read.rid,
        read.image_base
    ))
}

#[cfg(test)]
mod pe_typedef_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingMem {
        base: u64,
        bytes: Vec<u8>,
        reads: AtomicUsize,
    }

    impl Source for CountingMem {
        fn read(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let start = addr.checked_sub(self.base)? as usize;
            let end = start.checked_add(len)?;
            Some(self.bytes.get(start..end)?.to_vec())
        }
    }

    fn put_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    fn build_synthetic_pe(types: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x1000];
        // DOS + PE header
        let pe = 0x80usize;
        put_u32(&mut buf, 0x3C, pe as u32);
        put_u32(&mut buf, pe, 0x0000_4550);
        put_u16(&mut buf, pe + 24, 0x20B); // PE32+
        put_u32(&mut buf, pe + 24 + 112 + 14 * 8, 0x200); // CLI dir RVA
        // CLI header -> metadata at 0x300
        put_u32(&mut buf, 0x200 + 8, 0x300);
        put_u32(&mut buf, 0x200 + 12, 0x400);
        // Metadata BSJB header
        let md = 0x300usize;
        put_u32(&mut buf, md, 0x424A_5342);
        put_u32(&mut buf, md + 12, 12); // version string len
        put_u16(&mut buf, md + 16 + 12 + 2, 2); // 2 streams
        let sh = md + 16 + 12 + 4;
        // Stream 0: #~ at md+0x100
        put_u32(&mut buf, sh, 0x100);
        put_u32(&mut buf, sh + 4, 0x100);
        buf[sh + 8..sh + 11].copy_from_slice(b"#~\0");
        // Stream 1: #Strings at md+0x200
        let sh2 = sh + 12;
        put_u32(&mut buf, sh2, 0x200);
        put_u32(&mut buf, sh2 + 4, 0x200);
        buf[sh2 + 8..sh2 + 17].copy_from_slice(b"#Strings\0");
        // #~ table header: only TypeDef (bit 2) present
        let td_hdr = md + 0x100;
        buf[td_hdr + 6] = 0; // 2-byte string/guid indices
        put_u64(&mut buf, td_hdr + 8, 1 << 2);
        put_u32(&mut buf, td_hdr + 24, types.len() as u32);
        // #Strings heap starts with empty string at index 0
        let strings_base = md + 0x200;
        let mut s_cursor = 1usize;
        let mut rows_off = td_hdr + 28;
        for (ns, name) in types {
            let name_idx = s_cursor as u16;
            buf[strings_base + s_cursor..strings_base + s_cursor + name.len()].copy_from_slice(name.as_bytes());
            s_cursor += name.len() + 1;
            let ns_idx = if ns.is_empty() {
                0u16
            } else {
                let idx = s_cursor as u16;
                buf[strings_base + s_cursor..strings_base + s_cursor + ns.len()].copy_from_slice(ns.as_bytes());
                s_cursor += ns.len() + 1;
                idx
            };
            // TypeDef row (14 bytes when all indices are 2-byte)
            put_u32(&mut buf, rows_off, 0);
            put_u16(&mut buf, rows_off + 4, name_idx);
            put_u16(&mut buf, rows_off + 6, ns_idx);
            rows_off += 14;
        }
        buf
    }

    #[test]
    fn resolves_typedef_names_and_caches_per_scope() {
        const BASE: u64 = 0x2000_0000;
        let bytes = build_synthetic_pe(&[
            ("osu.Desktop", "OsuGameDesktop"),
            ("osu.Game.Screens.RankingV2", "SoloResultsScreenV2"),
        ]);
        let mem = CountingMem { base: BASE, bytes, reads: AtomicUsize::new(0) };

        let cache = Arc::new(Mutex::new(TypedefCache::new()));
        let first = with_typedef_cache(&cache, || cached_typedef_lookup(&mem, BASE, 2));
        assert_eq!(first.as_deref(), Some("osu.Game.Screens.RankingV2.SoloResultsScreenV2"));
        let reads_after_first = mem.reads.load(Ordering::Relaxed);
        assert!(reads_after_first > 0);
        assert!(reads_after_first <= 20, "bulk reads should stay bounded (got {reads_after_first})");

        let second = with_typedef_cache(&cache, || cached_typedef_lookup(&mem, BASE, 2));
        assert_eq!(second.as_deref(), Some("osu.Game.Screens.RankingV2.SoloResultsScreenV2"));
        assert_eq!(mem.reads.load(Ordering::Relaxed), reads_after_first, "second lookup must hit cache");
    }
}
