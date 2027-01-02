// E-OS R-F10: import the TYPE, not just the module. In a `std` build `Vec` arrives via the
// prelude, so this file compiled; with `default-features = false` -- which is how the
// bootloader consumes this crate -- there is no prelude and the build failed. That is why
// the bootloader was resolving redoxfs from crates.io instead of this fork, leaving the code
// that UNLOCKS an encrypted root a different codebase from the one that creates it.
use alloc::vec::Vec;
use aes::Aes128;

/// E-OS R-502: read /scheme/sys/cpu and report whether the CPU advertises AES
/// (ARMv8 Crypto Extensions). This mirrors the runtime choice the `aes` crate
/// makes via the patched cpufeatures Redox detection.
#[cfg(all(target_arch = "aarch64", target_os = "redox"))]
fn aes_hw_available() -> bool {
    match std::fs::read_to_string("/scheme/sys/cpu") {
        Ok(text) => text.lines().any(|line| {
            line.strip_prefix("Features:")
                .map(|rest| rest.split_whitespace().any(|t| t == "aes"))
                .unwrap_or(false)
        }),
        Err(_) => false,
    }
}
use alloc::{
    collections::{BTreeMap, VecDeque},
    vec,
};
use core::mem;
use syscall::error::{Error, Result, EIO, EKEYREJECTED, ENOENT, ENOKEY};
use xts_mode::{get_tweak_default, Xts128};

#[cfg(feature = "std")]
use crate::{AllocEntry, AllocList, BlockData, BlockTrait, Key, KeySlot, Node, Salt, TreeList};
use crate::{
    Allocator, BlockAddr, BlockLevel, BlockMeta, Disk, Header, Transaction, BLOCK_SIZE,
    HEADER_RING, RECORD_SIZE,
};

fn compress_cache() -> Vec<u8> {
    vec![0; lz4_flex::block::get_maximum_output_size(RECORD_SIZE as usize)]
}

/// A file system
pub struct FileSystem<D: Disk> {
    //TODO: make private
    pub disk: D,
    //TODO: make private
    pub block: u64,
    //TODO: make private
    pub header: Header,
    pub(crate) allocator: Allocator,
    pub(crate) cipher_opt: Option<Xts128<Aes128>>,
    pub(crate) compress_cache: Vec<u8>,
    pub node_usages: BTreeMap<u32, u64>,
    /// See [`FileSystem::track_released_nodes`]
    pub(crate) released_nodes: Option<Vec<u32>>,
    /// See [`FileSystem::set_group_commit`]
    pub(crate) group_commit: bool,
    /// Number of transactions committed in memory since the header was last written to disk
    pub(crate) pending_commits: u64,
    /// Blocks freed by those transactions. The header on disk may still use them.
    pub(crate) pending_free: Vec<BlockAddr>,
}

impl<D: Disk> FileSystem<D> {
    /// Remember the ids of deleted nodes, for [`FileSystem::take_released_nodes`].
    ///
    /// The id of a deleted node goes to the next node that is created. Whoever keeps anything by
    /// node id must forget it in between, or it ends up in a file it does not belong to.
    pub fn track_released_nodes(&mut self) {
        self.released_nodes.get_or_insert_with(Vec::new);
    }

    /// The ids of the nodes deleted since the last call. An id may already be in use again.
    pub fn take_released_nodes(&mut self) -> Vec<u32> {
        self.released_nodes
            .as_mut()
            .map(mem::take)
            .unwrap_or_default()
    }

    /// Open a file system on a disk
    pub fn open(
        mut disk: D,
        password_opt: Option<&[u8]>,
        block_opt: Option<u64>,
        cleanup: bool,
    ) -> Result<Self> {
        for ring_block in block_opt.map_or(0..65536, |x| x..x + 1) {
            let mut header = Header::default();
            unsafe { disk.read_at(ring_block, &mut header)? };

            // Skip invalid headers
            if !header.valid() {
                continue;
            }

            let block = ring_block - (header.generation() % HEADER_RING);
            for i in 0..HEADER_RING {
                let mut other_header = Header::default();
                unsafe { disk.read_at(block + i, &mut other_header)? };

                // Skip invalid headers
                if !other_header.valid() {
                    continue;
                }

                // If this is a newer header, use it
                if other_header.generation() > header.generation() {
                    header = other_header;
                }
            }

            let cipher_opt = match password_opt {
                Some(password) => {
                    if !header.encrypted() {
                        // Header not encrypted but password provided
                        return Err(Error::new(EKEYREJECTED));
                    }
                    match header.cipher(password) {
                        Some(cipher) => Some(cipher),
                        None => {
                            // Header encrypted with a different password
                            return Err(Error::new(ENOKEY));
                        }
                    }
                }
                None => {
                    if header.encrypted() {
                        // Header encrypted but no password provided
                        return Err(Error::new(ENOKEY));
                    }
                    None
                }
            };

            let mut fs = FileSystem {
                disk,
                block,
                header,
                allocator: Allocator::default(),
                cipher_opt,
                compress_cache: compress_cache(),
                node_usages: BTreeMap::new(),
                released_nodes: None,
                group_commit: false,
                pending_commits: 0,
                pending_free: Vec::new(),
            };

            unsafe { fs.reset_allocator()? };

            if fs.cipher_opt.is_some() {
                fs.log_aes_backend();
            }

            if cleanup {
                fs.cleanup()?
            }

            return Ok(fs);
        }

        Err(Error::new(ENOENT))
    }

    /// Create a file system on a disk
    #[cfg(feature = "std")]
    pub fn create(
        disk: D,
        password_opt: Option<&[u8]>,
        ctime: u64,
        ctime_nsec: u32,
    ) -> Result<Self> {
        Self::create_reserved(disk, password_opt, &[], ctime, ctime_nsec)
    }

    /// Create a file system on a disk, with reserved data at the beginning
    /// Reserved data will be zero padded up to the nearest block
    /// We need to pass ctime and ctime_nsec in order to initialize the unix timestamps
    #[cfg(feature = "std")]
    pub fn create_reserved(
        mut disk: D,
        password_opt: Option<&[u8]>,
        reserved: &[u8],
        ctime: u64,
        ctime_nsec: u32,
    ) -> Result<Self> {
        let disk_size = disk.size()?;
        let disk_blocks = disk_size / BLOCK_SIZE;
        let block_offset = (reserved.len() as u64).div_ceil(BLOCK_SIZE);
        if disk_blocks < (block_offset + HEADER_RING + 4) {
            return Err(Error::new(syscall::error::ENOSPC));
        }
        let fs_blocks = disk_blocks - block_offset;

        // Fill reserved data, pad with zeroes
        for block in 0..block_offset as usize {
            let mut data = [0; BLOCK_SIZE as usize];

            let mut i = 0;
            while i < data.len() && block * BLOCK_SIZE as usize + i < reserved.len() {
                data[i] = reserved[block * BLOCK_SIZE as usize + i];
                i += 1;
            }

            unsafe {
                disk.write_at(block as u64, &data)?;
            }
        }

        let mut header = Header::new(fs_blocks * BLOCK_SIZE);

        let cipher_opt = match password_opt {
            Some(password) => {
                //TODO: handle errors
                header.key_slots[0] = KeySlot::new(
                    password,
                    Salt::new().unwrap(),
                    (Key::new().unwrap(), Key::new().unwrap()),
                )
                .unwrap();
                Some(header.key_slots[0].cipher(password).unwrap())
            }
            None => None,
        };

        let mut fs = FileSystem {
            disk,
            block: block_offset,
            header,
            allocator: Allocator::default(),
            cipher_opt,
            compress_cache: compress_cache(),
            node_usages: BTreeMap::new(),
            released_nodes: None,
            group_commit: false,
            pending_commits: 0,
            pending_free: Vec::new(),
        };

        // Write header generation zero
        let count = unsafe { fs.disk.write_at(fs.block, &fs.header)? };
        if count != core::mem::size_of_val(&fs.header) {
            // Wrote wrong number of bytes
            #[cfg(feature = "log")]
            log::error!("CREATE: WRONG NUMBER OF BYTES");
            return Err(Error::new(syscall::error::EIO));
        }

        // Set tree and alloc pointers and write header generation one
        fs.tx(|tx| unsafe {
            let tree = BlockData::new(
                BlockAddr::new(HEADER_RING + 1, BlockMeta::default()),
                TreeList::empty(BlockLevel::default()).unwrap(),
            );

            let mut alloc = BlockData::new(
                BlockAddr::new(HEADER_RING + 2, BlockMeta::default()),
                AllocList::empty(BlockLevel::default()).unwrap(),
            );

            let alloc_free = fs_blocks - (HEADER_RING + 4);
            alloc.data_mut().entries[0] = AllocEntry::new(HEADER_RING + 4, alloc_free as i64);

            tx.header.tree = tx.write_block(tree)?;
            tx.header.alloc = tx.write_block(alloc)?;
            tx.header_changed = true;

            Ok(())
        })?;

        unsafe {
            fs.reset_allocator()?;
        }

        if fs.cipher_opt.is_some() {
            fs.log_aes_backend();
        }

        fs.tx(|tx| unsafe {
            let mut root = BlockData::new(
                BlockAddr::new(HEADER_RING + 3, BlockMeta::default()),
                Node::new(Node::MODE_DIR | 0o755, 0, 0, ctime, ctime_nsec),
            );
            root.data_mut().set_links(1);
            let root_ptr = tx.write_block(root)?;
            assert_eq!(tx.insert_tree(root_ptr)?.id(), 1);
            Ok(())
        })?;

        fs.cleanup()?;

        Ok(fs)
    }

    /// Release unused nodes and squash allocation log, happens on mount (with cleanup) and unmount
    pub fn cleanup(&mut self) -> Result<()> {
        let mut tx = Transaction::new(self);
        tx.release_unused_nodes()?;
        tx.commit(true)
    }

    /// Let several transactions share one header write, and with it the two disk syncs it needs.
    ///
    /// A transaction still writes its blocks at once, but not the header, so a power cut can undo
    /// the transactions since the last [`FileSystem::sync`]. It undoes the newest ones and never
    /// leaves a mix. The caller must call `sync` soon after a change, when durability is asked
    /// for, and before it drops the filesystem.
    pub fn set_group_commit(&mut self, group_commit: bool) -> Result<()> {
        self.sync()?;
        self.group_commit = group_commit;
        Ok(())
    }

    /// Whether there are transactions that only [`FileSystem::sync`] makes durable
    pub fn needs_sync(&self) -> bool {
        self.pending_commits > 0
    }

    /// Make every committed transaction durable
    pub fn sync(&mut self) -> Result<()> {
        if self.needs_sync() {
            let header = self.header;
            self.write_header(&header)?;
            self.pending_commits = 0;
            for addr in mem::take(&mut self.pending_free) {
                self.allocator.deallocate(addr);
            }
        }
        Ok(())
    }

    /// Write a header whose blocks have all been written
    pub(crate) fn write_header(&mut self, header: &Header) -> Result<()> {
        // The header must not reach the medium before the blocks it points to: mounting takes the
        // newest valid header and does not look back if one of its blocks is missing.
        self.disk.sync()?;

        let gen_block = header.generation() % HEADER_RING;
        let count = unsafe { self.disk.write_at(self.block + gen_block, header)? };
        if count != mem::size_of_val(header) {
            // Wrote wrong number of bytes
            #[cfg(feature = "log")]
            log::error!("WRITE_HEADER: WRONG NUMBER OF BYTES");
            return Err(Error::new(EIO));
        }

        // The next transaction may overwrite blocks that only the previous header still uses, so
        // this header must be durable before that. It also makes a committed change durable.
        self.disk.sync()
    }

    /// Number of free blocks, including those that become usable with the next sync
    pub fn free_blocks(&self) -> u64 {
        let pending: u64 = self
            .pending_free
            .iter()
            .map(|addr| addr.level().blocks::<u64>())
            .sum();
        self.allocator.free() + pending
    }

    /// start a filesystem transaction, required for making any changes
    pub fn tx<F: FnOnce(&mut Transaction<D>) -> Result<T>, T>(&mut self, f: F) -> Result<T> {
        let mut tx = Transaction::new(self);
        let t = f(&mut tx)?;
        tx.commit(false)?;
        Ok(t)
    }

    pub fn allocator(&self) -> &Allocator {
        &self.allocator
    }

    /// Unsafe as it can corrupt the filesystem
    pub unsafe fn allocator_mut(&mut self) -> &mut Allocator {
        &mut self.allocator
    }

    /// Reset allocator to state stored on disk
    ///
    /// # Safety
    /// Unsafe, it must only be called when opening the filesystem
    unsafe fn reset_allocator(&mut self) -> Result<()> {
        self.allocator = Allocator::default();

        // To avoid having to update all prior alloc blocks, there is only a previous pointer
        // This means we need to roll back all allocations. Currently we do this by reading the
        // alloc log into a buffer to reverse it.
        let mut allocs = VecDeque::new();
        self.tx(|tx| {
            let mut alloc_ptr = tx.header.alloc;
            while !alloc_ptr.is_null() {
                let alloc = tx.read_block(alloc_ptr)?;
                alloc_ptr = alloc.data().prev;
                allocs.push_front(alloc);
            }
            Ok(())
        })?;

        for alloc in allocs {
            for entry in alloc.data().entries.iter() {
                let index = entry.index();
                let count = entry.count();
                if count < 0 {
                    for i in 0..-count {
                        //TODO: replace assert with error?
                        let addr = BlockAddr::new(index + i as u64, BlockMeta::default());
                        assert_eq!(self.allocator.allocate_exact(addr), Some(addr));
                    }
                } else {
                    for i in 0..count {
                        let addr = BlockAddr::new(index + i as u64, BlockMeta::default());
                        self.allocator.deallocate(addr);
                    }
                }
            }
        }

        Ok(())
    }

    pub(crate) fn decrypt(&mut self, data: &mut [u8], addr: BlockAddr) -> bool {
        if let Some(ref cipher) = self.cipher_opt {
            cipher.decrypt_area(
                data,
                BLOCK_SIZE as usize,
                addr.index().into(),
                get_tweak_default,
            );
            true
        } else {
            // Do nothing if encryption is disabled
            false
        }
    }

    /// E-OS R-502: report which AES-XTS backend the `aes` crate selected. It
    /// uses the ARMv8 hardware path when the CPU advertises AES (detected via
    /// /scheme/sys/cpu on Redox), constant-time software otherwise. eprintln so
    /// it is visible without a logger (both mkfs and the mount console surface
    /// stderr).
    #[cfg(all(target_arch = "aarch64", target_os = "redox"))]
    pub(crate) fn log_aes_backend(&self) {
        eprintln!(
            "redoxfs: AES-XTS backend: {}",
            if aes_hw_available() {
                "hardware (ARMv8 Crypto Extensions)"
            } else {
                "software"
            }
        );
    }

    #[cfg(not(all(target_arch = "aarch64", target_os = "redox")))]
    pub(crate) fn log_aes_backend(&self) {}

    pub(crate) fn encrypt(&mut self, data: &mut [u8], addr: BlockAddr) -> bool {
        if let Some(ref cipher) = self.cipher_opt {
            cipher.encrypt_area(
                data,
                BLOCK_SIZE as usize,
                addr.index().into(),
                get_tweak_default,
            );
            true
        } else {
            // Do nothing if encryption is disabled
            false
        }
    }
}
