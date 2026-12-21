// SPDX-License-Identifier: MIT

//! `[MS-PST] §2.2.2.7.2 – §2.2.2.7.6` Allocation Map (`AMap`), `PMap`, `FMap`, and `FPMap` management
//! for Unicode v23 PSTs (supports archives > 4 GiB and > 64 GiB).
//!
//! Layout per AMap index `k` (`ib_amap(k) = 0x4400 + k * 0x3E000`):
//! - `AMap` (`ptype = 0x84`): at `ib_amap(k) + 0` (always; reserves `bitmap[0] = 0xFF`)
//! - `PMap` (`ptype = 0x83`): when `k % 8 == 0`, at `ib_amap(k) + 512` (reserves `bitmap[1] = 0xFF`)
//! - `FMap` (`ptype = 0x82`): when `k >= 128 && (k - 128) % 496 == 0`, at `ib_amap(k) + 1024` (reserves `bitmap[2] = 0xFF`)
//! - `FPMap` (`ptype = 0x85`): when `k >= 8192 && (k - 8192) % 31744 == 0`, at `ib_amap(k) + 1536` (reserves `bitmap[3] = 0xFF`)

use alloc::vec;
use alloc::vec::Vec;

use crate::crc::compute_crc;
use crate::error::{PstError, PstResult};
use crate::ndb::header::FIRST_AMAP_OFFSET;
use rimio::{RimIO, RimRead};

/// Page type for Free Map pages (`ptypeFMap`).
pub const PTYPE_FMAP: u8 = 0x82;
/// Page type for Allocation Page Map pages (`ptypePMap`).
pub const PTYPE_PMAP: u8 = 0x83;
/// Page type for Allocation Map pages (`ptypeAMap`).
pub const PTYPE_AMAP: u8 = 0x84;
/// Page type for Free Page Map pages (`ptypeFPMap`).
pub const PTYPE_FPMAP: u8 = 0x85;

/// Allocation granularity in bytes (64 bytes per bit).
pub const AMAP_UNIT: u64 = 64;
/// Size of an AMap/PMap/FMap/FPMap page in bytes (Unicode v23).
pub const AMAP_PAGE_SIZE: usize = 512;
/// Bitmap payload size per map page.
pub const AMAP_BITMAP_BYTES: usize = 496;
/// Number of bits per AMap page (`496 * 8 = 3968`).
pub const AMAP_BITS_PER_PAGE: usize = AMAP_BITMAP_BYTES * 8;
/// Total file bytes covered by one AMap page (`3968 * 64 = 253,952 = 0x3E000`).
pub const AMAP_COVERAGE_BYTES: u64 = (AMAP_BITS_PER_PAGE as u64) * AMAP_UNIT;

/// Number of AMaps covered by inline `HEADER.rgbFM`.
pub const FMAP_FIRST_AMAP_COUNT: usize = 128;
/// Number of AMaps covered by each external `FMap` page.
pub const FMAP_AMAPS_PER_PAGE: usize = AMAP_BITMAP_BYTES; // 496
/// Number of AMaps covered by each `PMap` page.
pub const PMAP_AMAPS_PER_PAGE: usize = 8;
/// Number of AMaps covered by inline `HEADER.rgbFP` (`128 * 64 = 8192`, ~2 GiB).
pub const FPMAP_FIRST_AMAP_COUNT: usize = 128 * 64;
/// Number of AMaps covered by each external `FPMap` page (`496 * 64 = 31744`, ~8 GiB).
pub const FPMAP_AMAPS_PER_PAGE: usize = AMAP_BITMAP_BYTES * 64;

/// Aligns `len` up to the next multiple of 64 bytes.
#[inline]
pub const fn align64(len: u64) -> u64 {
    (len + 63) & !63
}

/// Aligns `len` up to the next multiple of 512 bytes.
#[inline]
pub const fn align512(len: u64) -> u64 {
    (len + 511) & !511
}

/// Returns `true` if AMap index `k` hosts a `PMap` page at `ib_amap(k) + 512`.
#[inline]
pub const fn amap_has_pmap(k: usize) -> bool {
    k.is_multiple_of(PMAP_AMAPS_PER_PAGE)
}

/// Returns `true` if AMap index `k` hosts an external `FMap` page at `ib_amap(k) + 1024`.
#[inline]
pub const fn amap_has_fmap(k: usize) -> bool {
    k >= FMAP_FIRST_AMAP_COUNT && (k - FMAP_FIRST_AMAP_COUNT).is_multiple_of(FMAP_AMAPS_PER_PAGE)
}

/// Returns `true` if AMap index `k` hosts an external `FPMap` page at `ib_amap(k) + 1536`.
#[inline]
pub const fn amap_has_fpmap(k: usize) -> bool {
    k >= FPMAP_FIRST_AMAP_COUNT && (k - FPMAP_FIRST_AMAP_COUNT).is_multiple_of(FPMAP_AMAPS_PER_PAGE)
}

/// Serializes any 512-byte map page (`AMap`, `PMap`, `FMap`, `FPMap`) with its `PAGETRAILER`.
pub fn serialize_map_page(
    ptype: u8,
    ib: u64,
    payload: &[u8; AMAP_BITMAP_BYTES],
) -> [u8; AMAP_PAGE_SIZE] {
    let mut buf = [0u8; AMAP_PAGE_SIZE];
    buf[0..AMAP_BITMAP_BYTES].copy_from_slice(payload);
    buf[496] = ptype;
    buf[497] = ptype;
    // wSig = 0 for all map pages
    buf[498..500].copy_from_slice(&0u16.to_le_bytes());
    let crc = compute_crc(&buf[0..AMAP_BITMAP_BYTES]);
    buf[500..504].copy_from_slice(&crc.to_le_bytes());
    // Special convention: map page trailer bid == ib
    buf[504..512].copy_from_slice(&ib.to_le_bytes());
    buf
}

/// Validates a 512-byte map page (`AMap`, `PMap`, `FMap`, `FPMap`) at `ib`.
pub fn verify_map_page<R: RimRead + ?Sized>(
    io: &mut R,
    ib: u64,
    expected_ptype: u8,
) -> PstResult<[u8; AMAP_BITMAP_BYTES]> {
    let mut buf = [0u8; AMAP_PAGE_SIZE];
    io.read_at(ib, &mut buf)?;
    if buf[496] != expected_ptype || buf[497] != expected_ptype {
        return Err(PstError::Corrupted("invalid map page type"));
    }
    let expected_crc = u32::from_le_bytes(buf[500..504].try_into().unwrap());
    let actual_crc = compute_crc(&buf[0..AMAP_BITMAP_BYTES]);
    if expected_crc != actual_crc {
        return Err(PstError::CrcMismatch {
            context: "map page",
            expected: expected_crc,
            actual: actual_crc,
        });
    }
    let mut payload = [0u8; AMAP_BITMAP_BYTES];
    payload.copy_from_slice(&buf[0..AMAP_BITMAP_BYTES]);
    Ok(payload)
}

/// Single in-memory AMap page.
#[derive(Debug, Clone)]
pub struct AMapPage {
    /// Absolute file offset of this AMap page (`0x4400 + index * 0x3E000`).
    pub ib: u64,
    /// 496-byte allocation bitmap (`1` = allocated, `0` = free).
    pub bitmap: [u8; AMAP_BITMAP_BYTES],
    /// Cached count of free 64-byte slots in `bitmap` (`0..=3968`).
    free_units: u16,
    /// Whether this page has been modified and needs flushing.
    pub dirty: bool,
}

impl AMapPage {
    /// Creates a new empty AMap page at `ib` (for AMap index `k`), reserving its own 512 bytes
    /// plus any co-located `PMap`, `FMap`, and `FPMap` pages.
    pub fn new_for_index(k: usize) -> Self {
        let ib = FIRST_AMAP_OFFSET + (k as u64) * AMAP_COVERAGE_BYTES;
        let mut bitmap = [0u8; AMAP_BITMAP_BYTES];
        let mut used = 8u16;
        bitmap[0] = 0xFF; // AMap page itself (+0)
        if amap_has_pmap(k) {
            bitmap[1] = 0xFF; // PMap page (+512)
            used += 8;
        }
        if amap_has_fmap(k) {
            bitmap[2] = 0xFF; // FMap page (+1024)
            used += 8;
        }
        if amap_has_fpmap(k) {
            bitmap[3] = 0xFF; // FPMap page (+1536)
            used += 8;
        }
        Self {
            ib,
            bitmap,
            free_units: (AMAP_BITS_PER_PAGE as u16) - used,
            dirty: true,
        }
    }

    /// Reads an AMap page from `io` at `ib`.
    pub fn read_from<R: RimRead + ?Sized>(io: &mut R, ib: u64) -> PstResult<Self> {
        let bitmap = verify_map_page(io, ib, PTYPE_AMAP)?;
        let free_units: u16 = bitmap.iter().map(|b| b.count_zeros() as u16).sum();
        Ok(Self {
            ib,
            bitmap,
            free_units,
            dirty: false,
        })
    }

    /// Serializes the 512-byte AMap page with its `PAGETRAILER`.
    pub fn to_bytes(&self) -> [u8; AMAP_PAGE_SIZE] {
        serialize_map_page(PTYPE_AMAP, self.ib, &self.bitmap)
    }

    /// Returns the number of free bytes in this AMap page (O(1) cached).
    #[inline]
    pub fn free_bytes(&self) -> u64 {
        (self.free_units as u64) * AMAP_UNIT
    }

    /// Computes the longest contiguous run of free 64-byte slots in this AMap, capped at `255`
    /// (used for `HEADER.rgbFM` and external `FMap` pages per `[MS-PST] §2.2.2.7.5`).
    pub fn max_free_slots(&self) -> u8 {
        let mut best = 0u16;
        let mut cur = 0u16;
        for &b in &self.bitmap {
            if b == 0 {
                cur = cur.saturating_add(8);
                if cur >= 255 {
                    return 255;
                }
                if cur > best {
                    best = cur;
                }
            } else if b == 0xFF {
                cur = 0;
            } else {
                for bit in (0..8).rev() {
                    if (b & (1 << bit)) == 0 {
                        cur += 1;
                        if cur >= 255 {
                            return 255;
                        }
                        if cur > best {
                            best = cur;
                        }
                    } else {
                        cur = 0;
                    }
                }
            }
        }
        best as u8
    }

    /// Checks whether bit `bit_idx` (`0..3968`) is set.
    #[inline]
    pub fn is_allocated(&self, bit_idx: usize) -> bool {
        let byte = bit_idx / 8;
        let bit = 7 - (bit_idx % 8); // MSB-first per [MS-PST] §2.2.2.7.2!
        (self.bitmap[byte] & (1 << bit)) != 0
    }

    /// Sets or clears bit `bit_idx` (`0..3968`), maintaining `free_units` in O(1).
    #[inline]
    fn set_bit(&mut self, bit_idx: usize, allocated: bool) {
        let byte = bit_idx / 8;
        let mask = 1u8 << (7 - (bit_idx % 8)); // MSB-first!
        let was_allocated = (self.bitmap[byte] & mask) != 0;
        if allocated && !was_allocated {
            self.bitmap[byte] |= mask;
            self.free_units = self.free_units.saturating_sub(1);
            self.dirty = true;
        } else if !allocated && was_allocated {
            self.bitmap[byte] &= !mask;
            self.free_units = self.free_units.saturating_add(1);
            self.dirty = true;
        }
    }

    /// Tries to allocate `num_units` contiguous 64-byte slots, aligned to `align_units`.
    pub fn try_alloc(&mut self, num_units: usize, align_units: usize) -> Option<u64> {
        if num_units == 0 || num_units > self.free_units as usize {
            return None;
        }
        let step = align_units.max(1);
        let mut start = 8usize.div_ceil(step) * step;
        while start + num_units <= AMAP_BITS_PER_PAGE {
            // Fast-skip completely full 8-slot bytes
            if start.is_multiple_of(8) && self.bitmap[start / 8] == 0xFF {
                start = (start + 8).div_ceil(step) * step;
                continue;
            }
            let mut ok = true;
            for i in 0..num_units {
                if self.is_allocated(start + i) {
                    let next = start + i + 1;
                    start = next.div_ceil(step) * step;
                    ok = false;
                    break;
                }
            }
            if ok {
                for i in 0..num_units {
                    self.set_bit(start + i, true);
                }
                return Some(self.ib + (start as u64) * AMAP_UNIT);
            }
        }
        None
    }

    /// Frees `num_units` contiguous 64-byte slots starting at `bit_idx`.
    pub fn free_units(&mut self, bit_idx: usize, num_units: usize) {
        for i in 0..num_units {
            if bit_idx + i < AMAP_BITS_PER_PAGE {
                self.set_bit(bit_idx + i, false);
            }
        }
    }
}

/// Manages all `AMap`, `PMap`, `FMap`, and `FPMap` pages for a Unicode v23 PST file.
#[derive(Debug, Clone)]
pub struct AMapManager {
    pages: Vec<AMapPage>,
    /// Next-fit allocation hint (avoids O(N^2) rescanning of full AMap pages).
    alloc_hint: usize,
}

impl AMapManager {
    /// Creates a fresh AMap manager with 1 AMap page at `0x4400`.
    pub fn new() -> Self {
        Self {
            pages: vec![AMapPage::new_for_index(0)],
            alloc_hint: 0,
        }
    }

    /// Loads all existing AMap pages from `io` up to `ib_file_eof`.
    pub fn load<R: RimRead + ?Sized>(io: &mut R, ib_file_eof: u64) -> PstResult<Self> {
        if ib_file_eof < FIRST_AMAP_OFFSET + AMAP_PAGE_SIZE as u64 {
            return Err(PstError::Corrupted("file smaller than first AMap"));
        }
        let mut pages = Vec::new();
        let mut ib = FIRST_AMAP_OFFSET;
        while ib < ib_file_eof {
            pages.push(AMapPage::read_from(io, ib)?);
            ib += AMAP_COVERAGE_BYTES;
        }
        Ok(Self {
            pages,
            alloc_hint: 0,
        })
    }

    /// Ensures the manager has at least `min_pages` AMap segments (useful for testing > 4 GiB layouts).
    pub fn ensure_amap_count(&mut self, min_pages: usize) {
        while self.pages.len() < min_pages {
            let k = self.pages.len();
            self.pages.push(AMapPage::new_for_index(k));
        }
    }

    /// Returns the total file size covering all AMap segments (`0x4400 + n * 0x3E000`).
    #[inline]
    pub fn file_eof(&self) -> u64 {
        FIRST_AMAP_OFFSET + (self.pages.len() as u64) * AMAP_COVERAGE_BYTES
    }

    /// Returns the offset of the last AMap page.
    #[inline]
    pub fn ib_amap_last(&self) -> u64 {
        self.pages.last().map(|p| p.ib).unwrap_or(FIRST_AMAP_OFFSET)
    }

    /// Returns total free bytes across all AMap pages.
    pub fn total_free_bytes(&self) -> u64 {
        self.pages.iter().map(|p| p.free_bytes()).sum()
    }

    /// Returns the inline `HEADER.rgbFM` (`[u8; 128]`) summary for AMap pages `0..128`.
    pub fn build_header_rgb_fm(&self) -> [u8; 128] {
        let mut fm = [0u8; 128];
        for (slot, page) in fm.iter_mut().zip(self.pages.iter()) {
            *slot = page.max_free_slots();
        }
        fm
    }

    /// Returns a slice of all AMap pages.
    pub fn pages(&self) -> &[AMapPage] {
        &self.pages
    }

    /// Allocates a 64-byte-aligned data block of `aligned_size` bytes (strict O(1) amortized).
    pub fn alloc_block(&mut self, aligned_size: usize) -> PstResult<u64> {
        let size = align64(aligned_size as u64) as usize;
        let num_units = size / (AMAP_UNIT as usize);
        let len = self.pages.len();
        let start_idx = self.alloc_hint.min(len);
        for idx in start_idx..len {
            if self.pages[idx].free_units as usize >= num_units
                && let Some(ib) = self.pages[idx].try_alloc(num_units, 1)
            {
                self.alloc_hint = idx;
                return Ok(ib);
            }
        }
        let next_k = self.pages.len();
        let mut page = AMapPage::new_for_index(next_k);
        let ib = page.try_alloc(num_units, 1).ok_or(PstError::OutOfSpace)?;
        self.pages.push(page);
        self.alloc_hint = next_k;
        Ok(ib)
    }

    /// Allocates a 512-byte-aligned page (for BBT / NBT) in O(1) amortized time.
    pub fn alloc_page(&mut self) -> PstResult<u64> {
        let len = self.pages.len();
        let start_idx = self.alloc_hint.min(len);
        for idx in start_idx..len {
            if self.pages[idx].free_units >= 8
                && let Some(ib) = self.pages[idx].try_alloc(8, 8)
            {
                self.alloc_hint = idx;
                return Ok(ib);
            }
        }
        let next_k = self.pages.len();
        let mut page = AMapPage::new_for_index(next_k);
        let ib = page.try_alloc(8, 8).ok_or(PstError::OutOfSpace)?;
        self.pages.push(page);
        self.alloc_hint = next_k;
        Ok(ib)
    }

    /// Frees a previously allocated region `[ib, ib + aligned_size)`.
    pub fn free_region(&mut self, ib: u64, aligned_size: usize) {
        if ib < FIRST_AMAP_OFFSET {
            return;
        }
        let rel = ib - FIRST_AMAP_OFFSET;
        let page_idx = (rel / AMAP_COVERAGE_BYTES) as usize;
        let bit_idx = ((rel % AMAP_COVERAGE_BYTES) / AMAP_UNIT) as usize;
        let num_units = (align64(aligned_size as u64) / AMAP_UNIT) as usize;
        if let Some(page) = self.pages.get_mut(page_idx) {
            page.free_units(bit_idx, num_units);
            if page_idx < self.alloc_hint {
                self.alloc_hint = page_idx;
            }
        }
    }

    /// Checks if the range `[ib, ib + aligned_size)` is marked allocated in AMap.
    pub fn is_range_allocated(&self, ib: u64, aligned_size: usize) -> bool {
        if ib < FIRST_AMAP_OFFSET {
            return false;
        }
        let rel = ib - FIRST_AMAP_OFFSET;
        let page_idx = (rel / AMAP_COVERAGE_BYTES) as usize;
        let bit_idx = ((rel % AMAP_COVERAGE_BYTES) / AMAP_UNIT) as usize;
        let num_units = (align64(aligned_size as u64) / AMAP_UNIT) as usize;
        let Some(page) = self.pages.get(page_idx) else {
            return false;
        };
        if bit_idx + num_units > AMAP_BITS_PER_PAGE {
            return false;
        }
        (0..num_units).all(|i| page.is_allocated(bit_idx + i))
    }

    /// Ensures the backing storage covers `file_eof()` and flushes all dirty `AMap`, `PMap`,
    /// `FMap` (> 32 MiB), and `FPMap` (> 2 GiB) pages.
    pub fn flush<IO: RimIO + ?Sized>(&mut self, io: &mut IO) -> PstResult<()> {
        let eof = self.file_eof();
        let cur_len = io.total_size().unwrap_or(0);
        if cur_len < eof {
            io.write_at(eof - 1, &[0])?;
        }

        let num_amaps = self.pages.len();
        let mut dirty_fmap_groups: Vec<usize> = Vec::new();
        let mut dirty_fpmap_groups: Vec<usize> = Vec::new();

        for (k, page) in self.pages.iter_mut().enumerate() {
            if page.dirty {
                let bytes = page.to_bytes();
                io.write_at(page.ib, &bytes)?;

                // Write co-located PMap page when k % 8 == 0
                if amap_has_pmap(k) {
                    let pmap_ib = page.ib + AMAP_PAGE_SIZE as u64;
                    let pmap_bytes =
                        serialize_map_page(PTYPE_PMAP, pmap_ib, &[0xFF; AMAP_BITMAP_BYTES]);
                    io.write_at(pmap_ib, &pmap_bytes)?;
                }

                // Track affected external FMap / FPMap pages
                if k >= FMAP_FIRST_AMAP_COUNT {
                    let g = (k - FMAP_FIRST_AMAP_COUNT) / FMAP_AMAPS_PER_PAGE;
                    if !dirty_fmap_groups.contains(&g) {
                        dirty_fmap_groups.push(g);
                    }
                }
                if k >= FPMAP_FIRST_AMAP_COUNT {
                    let g = (k - FPMAP_FIRST_AMAP_COUNT) / FPMAP_AMAPS_PER_PAGE;
                    if !dirty_fpmap_groups.contains(&g) {
                        dirty_fpmap_groups.push(g);
                    }
                }

                page.dirty = false;
            }
        }

        // Write affected external FMap pages (ptype = 0x82, at ib_amap(k0) + 1024)
        for g in dirty_fmap_groups {
            let k0 = FMAP_FIRST_AMAP_COUNT + g * FMAP_AMAPS_PER_PAGE;
            if k0 >= num_amaps {
                continue;
            }
            let fmap_ib = self.pages[k0].ib + (2 * AMAP_PAGE_SIZE) as u64;
            let mut payload = [0u8; AMAP_BITMAP_BYTES];
            for (slot, page) in payload.iter_mut().zip(self.pages.iter().skip(k0)) {
                *slot = page.max_free_slots();
            }
            let bytes = serialize_map_page(PTYPE_FMAP, fmap_ib, &payload);
            io.write_at(fmap_ib, &bytes)?;
        }

        // Write affected external FPMap pages (ptype = 0x85, at ib_amap(k0) + 1536)
        for g in dirty_fpmap_groups {
            let k0 = FPMAP_FIRST_AMAP_COUNT + g * FPMAP_AMAPS_PER_PAGE;
            if k0 >= num_amaps {
                continue;
            }
            let fpmap_ib = self.pages[k0].ib + (3 * AMAP_PAGE_SIZE) as u64;
            let bytes = serialize_map_page(PTYPE_FPMAP, fpmap_ib, &[0xFF; AMAP_BITMAP_BYTES]);
            io.write_at(fpmap_ib, &bytes)?;
        }

        Ok(())
    }
}

impl Default for AMapManager {
    fn default() -> Self {
        Self::new()
    }
}
