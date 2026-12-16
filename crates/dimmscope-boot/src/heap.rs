//! Global allocator for the UEFI application.
//!
//! The firmware's allocator (boot services `AllocatePool`) may only be
//! called from the bootstrap processor. Test patterns allocate their error
//! lists while running on the application processors, so all heap
//! allocations go to a spin-locked heap carved out of pages obtained once at
//! start-up.

use linked_list_allocator::LockedHeap;
use uefi::table::boot::{AllocateType, BootServices, MemoryType};

#[global_allocator]
static HEAP: LockedHeap = LockedHeap::empty();

/// Heap size. Patterns need ~40 KiB per concurrent job; reports and the
/// SMBIOS copy need a few hundred KiB more.
pub const HEAP_BYTES: usize = 32 * 1024 * 1024;

/// Reserve the heap. Must run before anything allocates.
pub fn init(bs: &BootServices) -> bool {
    match bs.allocate_pages(
        AllocateType::AnyPages,
        MemoryType::LOADER_DATA,
        HEAP_BYTES / 4096,
    ) {
        Ok(addr) => {
            // SAFETY: the pages were just allocated for our exclusive use,
            // are identity mapped while boot services run, and are never
            // freed, so they outlive every allocation made from them.
            unsafe { HEAP.lock().init(addr as *mut u8, HEAP_BYTES) };
            true
        }
        Err(_) => false,
    }
}
