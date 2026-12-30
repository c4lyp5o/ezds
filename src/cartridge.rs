//! Direct boot of the two executable sections in a DS image.
pub struct Program<'a> {
    pub entry: u32,
    pub address: u32,
    pub bytes: &'a [u8],
}
pub fn program(image: &[u8], cpu: usize) -> Result<Program<'_>, String> {
    if image.len() < 512 || image.len() > 512 << 20 || cpu > 1 {
        return Err("invalid DS image size or CPU".into());
    }
    if !matches!(image[18], 0 | 2) {
        return Err("unsupported cartridge (DS mode required)".into());
    }
    let word = |i: usize| {
        let p = 32 + 16 * cpu + i;
        u32::from_le_bytes(image[p..p + 4].try_into().unwrap())
    };
    let (offset, entry, address, len) = (word(0), word(4), word(8), word(12));
    let end = address.checked_add(len).ok_or("load address overflow")?;
    if offset < 512
        || !(address..end).contains(&(entry & !1))
        || address & 3 != 0
        || !((address >= 0x02000000 && end <= 0x03000000 && len <= 4 << 20)
            || (cpu == 1 && address >= 0x037f8000 && end <= 0x03810000))
    {
        return Err(format!(
            "invalid ARM{} program range",
            if cpu == 0 { 9 } else { 7 }
        ));
    }
    let bytes = image
        .get(offset as usize..offset.checked_add(len).ok_or("size overflow")? as usize)
        .ok_or("truncated DS program")?;
    Ok(Program {
        entry,
        address,
        bytes,
    })
}
