//! Giving memory back.
//!
//! A room passes through ordinary memory on its way to the GPU and to the
//! disk, tens of megabytes at a time, and then never again. The system's
//! allocator hangs on to blocks that size after they are freed, in case more
//! are wanted, and for an app that sits in the background all day that
//! would be the greater part of what it takes up. So big blocks are asked
//! of the system directly, and are its own again the moment they are freed.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;

/// Anything smaller is worth keeping at hand.
const BIG: usize = 1 << 20;

pub struct Blocks;

fn big(layout: Layout) -> bool {
    // Pages are at least this well aligned, and nothing here asks for more.
    layout.size() >= BIG && layout.align() <= 4096
}

// SAFETY: a block goes back the way it came, because that depends on
// nothing but its layout; and pages fresh from the system are the size asked
// for or more, aligned to their own size, and full of zeros.
unsafe impl GlobalAlloc for Blocks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !big(layout) {
            return System.alloc(layout);
        }
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let pages = libc::mmap(null_mut(), layout.size(), access, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
        if pages == libc::MAP_FAILED {
            return null_mut();
        }
        pages.cast()
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if big(layout) {
            libc::munmap(block.cast(), layout.size());
        } else {
            System.dealloc(block, layout);
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if big(layout) {
            self.alloc(layout)
        } else {
            System.alloc_zeroed(layout)
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let wanted = Layout::from_size_align_unchecked(size, layout.align());
        if !big(layout) && !big(wanted) {
            return System.realloc(block, layout, size);
        }
        let new = self.alloc(wanted);
        if !new.is_null() {
            new.copy_from_nonoverlapping(block, layout.size().min(size));
            self.dealloc(block, layout);
        }
        new
    }
}

#[cfg(test)]
mod tests {
    /// Grown and shrunk across the line between the two kinds of block, a
    /// list keeps what is in it.
    #[test]
    fn growing_and_shrinking() {
        let mut list: Vec<u64> = vec![];
        for i in 0..400_000 {
            list.push(i);
        }
        assert!(list.iter().copied().eq(0..400_000));
        list.truncate(1000);
        list.shrink_to_fit();
        assert!(list.iter().copied().eq(0..1000));
        assert!(vec![0u8; 5 << 20].iter().all(|b| *b == 0));
    }
}
