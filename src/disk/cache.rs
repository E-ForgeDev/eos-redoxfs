use std::collections::{HashMap, VecDeque};
use std::{cmp, ptr};
use syscall::error::Result;

use crate::disk::Disk;
use crate::BLOCK_SIZE;

fn copy_memory(src: &[u8], dest: &mut [u8]) -> usize {
    let len = cmp::min(src.len(), dest.len());
    unsafe { ptr::copy(src.as_ptr(), dest.as_mut_ptr(), len) };
    len
}

pub struct DiskCache<T> {
    inner: T,
    cache: HashMap<u64, [u8; BLOCK_SIZE as usize]>,
    order: VecDeque<u64>,
    size: usize,
}

impl<T: Disk> DiskCache<T> {
    pub fn new(inner: T) -> Self {
        // 16 MB cache
        let size = 16 * 1024 * 1024 / BLOCK_SIZE as usize;
        DiskCache {
            inner,
            cache: HashMap::with_capacity(size),
            order: VecDeque::with_capacity(size),
            size,
        }
    }

    fn insert(&mut self, i: u64, data: [u8; BLOCK_SIZE as usize]) {
        while self.order.len() >= self.size {
            let removed = self.order.pop_front().unwrap();
            self.cache.remove(&removed);
        }

        self.cache.insert(i, data);
        self.order.push_back(i);
    }

    /// Forget a block. Used when a write stopped inside it, so this layer no longer knows what
    /// the medium holds there and must go back to the disk for it.
    fn invalidate(&mut self, i: u64) {
        self.cache.remove(&i);
    }
}

impl<T: Disk> Disk for DiskCache<T> {
    unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize> {
        // println!("Cache read at {}", block);

        let mut read = 0;
        let mut failed = false;
        for i in 0..buffer.len().div_ceil(BLOCK_SIZE as usize) {
            let block_i = block + i as u64;

            let buffer_i = i * BLOCK_SIZE as usize;
            let buffer_j = cmp::min(buffer_i + BLOCK_SIZE as usize, buffer.len());
            let buffer_slice = &mut buffer[buffer_i..buffer_j];

            if let Some(cache_buf) = self.cache.get_mut(&block_i) {
                read += copy_memory(cache_buf, buffer_slice);
            } else {
                failed = true;
                break;
            }
        }

        if failed {
            // The count the disk gives back is the only thing that says how much of the buffer
            // is real. Rebuilding it from buffer.len() reports a partial transfer as a full one
            // and makes every short-read guard above this layer (Transaction::read_block,
            // FileSystem::open) unreachable, so keep it and return it.
            let count = self.inner.read_at(block, buffer)?;
            // A disk that claims more than it was given nothing to fill is broken, but it must
            // not be able to index past the caller's buffer from in here.
            let count = cmp::min(count, buffer.len());

            // Cache only whole blocks the disk actually filled: the tail past `count` still
            // holds whatever the caller's buffer had, and caching that would serve it later as
            // if it had come from the medium.
            for i in 0..count / BLOCK_SIZE as usize {
                let block_i = block + i as u64;

                let buffer_i = i * BLOCK_SIZE as usize;
                let buffer_slice = &buffer[buffer_i..buffer_i + BLOCK_SIZE as usize];

                let mut cache_buf = [0; BLOCK_SIZE as usize];
                copy_memory(buffer_slice, &mut cache_buf);
                self.insert(block_i, cache_buf);
            }

            read = count;
        }

        Ok(read)
    }

    unsafe fn write_at(&mut self, block: u64, buffer: &[u8]) -> Result<usize> {
        //TODO: Write only blocks that have changed
        // println!("Cache write at {}", block);

        // A disk may accept less than it was asked for -- a request clamped at the end of a
        // device or partition does exactly that. Returning buffer.len() regardless hides it:
        // Transaction::sync's `count != raw.len()` check then cannot fire and the new
        // generation header is committed over a block that was only partly written.
        let written = self.inner.write_at(block, buffer)?;
        let written = cmp::min(written, buffer.len());

        // Cache only the whole blocks the disk took. The block the write stopped inside is on
        // the medium in a state this layer does not know, so drop any copy of it.
        for i in 0..written / BLOCK_SIZE as usize {
            let block_i = block + i as u64;

            let buffer_i = i * BLOCK_SIZE as usize;
            let buffer_slice = &buffer[buffer_i..buffer_i + BLOCK_SIZE as usize];

            let mut cache_buf = [0; BLOCK_SIZE as usize];
            copy_memory(buffer_slice, &mut cache_buf);
            self.insert(block_i, cache_buf);
        }
        if written % BLOCK_SIZE as usize != 0 {
            self.invalidate(block + (written / BLOCK_SIZE as usize) as u64);
        }

        Ok(written)
    }

    fn sync(&mut self) -> Result<()> {
        // Writes go straight through, so only the disk below has anything to commit.
        self.inner.sync()
    }

    fn size(&mut self) -> Result<u64> {
        self.inner.size()
    }
}
