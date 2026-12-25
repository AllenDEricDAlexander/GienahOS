//! FreeRTOS `heap_4`-style coalescing block allocator with watermark tracking.
//!
//! Uses an address-ordered free list and merges adjacent free blocks on `dealloc`
//! to prevent fragmentation on resource-constrained MCUs such as the ESP8266 (80 KB DRAM)
//! and STM32F103 (20 KB SRAM).

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};

use crate::config::KERNEL_HEAP_SIZE;
use crate::port;

const MIN_ALIGN: usize = 16;

#[repr(C, align(16))]
struct BlockHeader {
    /// Total size of this block in bytes, including `BlockHeader`.
    size: usize,
    /// Pointer to the next free block (sorted by ascending address), or null.
    next_free: *mut BlockHeader,
}

const HEADER_SIZE: usize = core::mem::size_of::<BlockHeader>();
const MIN_BLOCK_SIZE: usize = HEADER_SIZE * 2;

#[inline]
const fn align_up(val: usize, align: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

/// Snapshot of heap memory statistics (`xPortGetFreeHeapSize` / `xPortGetMinimumEverFreeHeapSize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub free_bytes: usize,
    pub used_bytes: usize,
    pub min_ever_free_bytes: usize,
    pub max_free_block_bytes: usize,
    pub fragmentation_pct: u8,
    pub active_allocations: usize,
}

/// Core coalescing heap implementation operating over a caller-supplied byte buffer.
pub struct HeapCore {
    initialized: bool,
    head: BlockHeader,
    total_bytes: usize,
    free_bytes: usize,
    min_ever_free_bytes: usize,
    active_allocations: usize,
}

impl HeapCore {
    pub const fn uninit() -> Self {
        Self {
            initialized: false,
            head: BlockHeader {
                size: 0,
                next_free: ptr::null_mut(),
            },
            total_bytes: 0,
            free_bytes: 0,
            min_ever_free_bytes: 0,
            active_allocations: 0,
        }
    }

    /// Initialize the heap over `[buf_ptr .. buf_ptr + buf_len)`.
    ///
    /// # Safety
    /// `buf_ptr` must be valid for writes of `buf_len` bytes for the lifetime of the heap.
    pub unsafe fn init(&mut self, buf_ptr: *mut u8, buf_len: usize) {
        let start = align_up(buf_ptr as usize, MIN_ALIGN);
        let end = (buf_ptr as usize + buf_len) & !(MIN_ALIGN - 1);
        assert!(
            end > start && (end - start) >= MIN_BLOCK_SIZE,
            "heap buffer too small"
        );

        let usable = end - start;
        let first = start as *mut BlockHeader;
        (*first).size = usable;
        (*first).next_free = ptr::null_mut();

        self.head.size = 0;
        self.head.next_free = first;
        self.total_bytes = usable;
        self.free_bytes = usable;
        self.min_ever_free_bytes = usable;
        self.active_allocations = 0;
        self.initialized = true;
    }

    #[inline]
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn stats(&self) -> HeapStats {
        let mut max_raw_block = 0usize;
        let mut curr = self.head.next_free;
        unsafe {
            while !curr.is_null() {
                if (*curr).size > max_raw_block {
                    max_raw_block = (*curr).size;
                }
                curr = (*curr).next_free;
            }
        }
        let frag = if self.free_bytes == 0 || max_raw_block >= self.free_bytes {
            0u8
        } else {
            let ratio = ((max_raw_block as u64) * 100) / (self.free_bytes as u64);
            (100u64.saturating_sub(ratio)).min(100) as u8
        };
        HeapStats {
            total_bytes: self.total_bytes,
            free_bytes: self.free_bytes,
            used_bytes: self.total_bytes.saturating_sub(self.free_bytes),
            min_ever_free_bytes: self.min_ever_free_bytes,
            max_free_block_bytes: max_raw_block.saturating_sub(HEADER_SIZE),
            fragmentation_pct: frag,
            active_allocations: self.active_allocations,
        }
    }

    /// Allocate memory matching `layout`, returning a non-null pointer on success.
    pub unsafe fn alloc(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if !self.initialized || layout.size() == 0 {
            return None;
        }
        let align = layout.align().max(MIN_ALIGN);
        let payload_size = align_up(layout.size(), MIN_ALIGN);

        let mut prev: *mut BlockHeader = &mut self.head;
        let mut curr: *mut BlockHeader = self.head.next_free;

        while !curr.is_null() {
            let block_start = curr as usize;
            let block_size = (*curr).size;
            let block_end = block_start + block_size;

            // Reserve space for a back-pointer right before the aligned user pointer
            // when alignment > MIN_ALIGN, or directly after BlockHeader when align == MIN_ALIGN.
            let min_user_addr = block_start + HEADER_SIZE;
            let aligned_user_addr = align_up(min_user_addr, align);
            let actual_header_addr = aligned_user_addr - HEADER_SIZE;
            let front_gap = actual_header_addr - block_start;

            // If alignment created a small front gap that cannot form a standalone free block,
            // push aligned_user_addr forward by `align` until front_gap == 0 or >= MIN_BLOCK_SIZE.
            let (aligned_user, header_addr, gap) =
                if front_gap != 0 && front_gap < MIN_BLOCK_SIZE {
                    let bumped = align_up(min_user_addr + MIN_BLOCK_SIZE, align);
                    let hdr = bumped - HEADER_SIZE;
                    (bumped, hdr, hdr - block_start)
                } else {
                    (aligned_user_addr, actual_header_addr, front_gap)
                };

            let needed_end = aligned_user.checked_add(payload_size)?;
            if needed_end <= block_end {
                let next_free = (*curr).next_free;

                // Optional front split if over-aligned allocation left a large front gap.
                let alloc_block = if gap >= MIN_BLOCK_SIZE {
                    (*curr).size = gap;
                    prev = curr;
                    let split = header_addr as *mut BlockHeader;
                    (*split).size = block_end - header_addr;
                    (*split).next_free = next_free;
                    (*prev).next_free = split;
                    split
                } else {
                    curr
                };

                let alloc_start = alloc_block as usize;
                let alloc_total = (*alloc_block).size;
                let used_block_size = (aligned_user + payload_size) - alloc_start;
                let tail_rem = alloc_total - used_block_size;

                if tail_rem >= MIN_BLOCK_SIZE {
                    let remainder = (alloc_start + used_block_size) as *mut BlockHeader;
                    (*remainder).size = tail_rem;
                    (*remainder).next_free = (*alloc_block).next_free;
                    (*prev).next_free = remainder;
                    (*alloc_block).size = used_block_size;
                } else {
                    (*prev).next_free = (*alloc_block).next_free;
                }

                (*alloc_block).next_free = ptr::null_mut();
                let final_size = (*alloc_block).size;
                self.free_bytes -= final_size;
                if self.free_bytes < self.min_ever_free_bytes {
                    self.min_ever_free_bytes = self.free_bytes;
                }
                self.active_allocations += 1;

                return NonNull::new(aligned_user as *mut u8);
            }

            prev = curr;
            curr = (*curr).next_free;
        }

        None
    }

    /// Free a block previously returned by `alloc`, coalescing with adjacent free blocks.
    pub unsafe fn dealloc(&mut self, ptr: NonNull<u8>) {
        let user_addr = ptr.as_ptr() as usize;
        let block = (user_addr - HEADER_SIZE) as *mut BlockHeader;
        let freed_size = (*block).size;

        self.free_bytes += freed_size;
        self.active_allocations = self.active_allocations.saturating_sub(1);

        // Find sorted insertion point by memory address.
        let mut prev: *mut BlockHeader = &mut self.head;
        while !(*prev).next_free.is_null() && ((*prev).next_free as usize) < (block as usize) {
            prev = (*prev).next_free;
        }

        let next = (*prev).next_free;

        // Coalesce with `next` if contiguous.
        if !next.is_null() && (block as usize + (*block).size) == (next as usize) {
            (*block).size += (*next).size;
            (*block).next_free = (*next).next_free;
        } else {
            (*block).next_free = next;
        }

        // Coalesce with `prev` (if `prev` is not the sentinel head) if contiguous.
        let head_ptr: *mut BlockHeader = &mut self.head;
        if prev != head_ptr && (prev as usize + (*prev).size) == (block as usize) {
            (*prev).size += (*block).size;
            (*prev).next_free = (*block).next_free;
        } else {
            (*prev).next_free = block;
        }
    }
}

#[repr(C, align(16))]
struct AlignedArena<const N: usize>([u8; N]);

/// Interrupt-safe RTOS Heap Allocator (`GlobalAlloc`-compatible).
pub struct GienahHeap<const N: usize = KERNEL_HEAP_SIZE> {
    arena: UnsafeCell<AlignedArena<N>>,
    core: UnsafeCell<HeapCore>,
}

// Safety: all access to `arena` and `core` is serialized through `port::with_critical_section`.
unsafe impl<const N: usize> Sync for GienahHeap<N> {}

impl<const N: usize> GienahHeap<N> {
    pub const fn new() -> Self {
        Self {
            arena: UnsafeCell::new(AlignedArena([0u8; N])),
            core: UnsafeCell::new(HeapCore::uninit()),
        }
    }

    #[inline]
    unsafe fn ensure_init(&self) -> &mut HeapCore {
        let core = &mut *self.core.get();
        if !core.is_initialized() {
            let buf = (*self.arena.get()).0.as_mut_ptr();
            core.init(buf, N);
        }
        core
    }

    /// Explicitly initialize the heap before starting the scheduler.
    pub fn init(&self) {
        port::with_critical_section(|| unsafe {
            let _ = self.ensure_init();
        });
    }

    /// Query current heap usage and historical low-water mark.
    pub fn stats(&self) -> HeapStats {
        port::with_critical_section(|| unsafe { self.ensure_init().stats() })
    }

    /// Allocate memory directly from this heap instance.
    pub fn allocate(&self, layout: Layout) -> Option<NonNull<u8>> {
        port::with_critical_section(|| unsafe { self.ensure_init().alloc(layout) })
    }

    /// Deallocate memory directly back to this heap instance.
    ///
    /// # Safety
    /// `ptr` must have been allocated from this `GienahHeap` instance.
    pub unsafe fn deallocate(&self, ptr: NonNull<u8>) {
        port::with_critical_section(|| {
            self.ensure_init().dealloc(ptr);
        });
    }
}

unsafe impl<const N: usize> GlobalAlloc for GienahHeap<N> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.allocate(layout)
            .map_or(ptr::null_mut(), |nn| nn.as_ptr())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if let Some(nn) = NonNull::new(ptr) {
            self.deallocate(nn);
        }
    }
}

/// Global system heap instance for `gienah-kernel` (installable via `#[global_allocator]` in board crates,
/// and used internally for dynamic task stack allocations when `alloc` is enabled).
pub static SYSTEM_HEAP: GienahHeap<KERNEL_HEAP_SIZE> = GienahHeap::new();

/// Zero-sized `#[global_allocator]` proxy forwarding allocations to [`SYSTEM_HEAP`]
/// so board crates share a single DRAM arena between task stacks and `alloc` collections.
pub struct SystemHeapProxy;

unsafe impl GlobalAlloc for SystemHeapProxy {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        GlobalAlloc::alloc(&SYSTEM_HEAP, layout)
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        GlobalAlloc::dealloc(&SYSTEM_HEAP, ptr, layout)
    }
}
