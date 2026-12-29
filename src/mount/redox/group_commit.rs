use std::time::Duration;

use libredox::{
    flag::{CLOCK_MONOTONIC, O_CLOEXEC, O_CREAT, O_RDWR},
    Fd,
};
use redox_scheme::Socket;
use syscall::{
    data::{Event, TimeSpec},
    error::{Error, Result, EINTR},
    flag::EventFlags,
};

use crate::{Disk, FileSystem};

/// Sync once no change has come for this long...
const SYNC_DELAY: Duration = Duration::from_millis(20);
/// ...or once this many delays have passed since the first change.
const SYNC_DELAYS_MAX: u32 = 10;
/// Pause after a sync that failed
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// How often to look at the clock while requests come without a pause
const BUSY_CHECK: u32 = 64;

const EVENT_SOCKET: usize = 0;
const EVENT_TIME: usize = 1;

/// Waits for requests on a nonblocking scheme socket, and syncs the filesystem in the meantime.
pub struct GroupCommit {
    event: Fd,
    time: Fd,
    armed: Option<Armed>,
}

struct Armed {
    /// Generation of the filesystem when the timer was set
    generation: u64,
    /// Delays that had passed by then
    delays: u32,
    /// Requests handled since then
    requests: u32,
    /// When the timer expires
    at: Duration,
}

fn now() -> Result<Duration> {
    let now = libredox::call::clock_gettime(CLOCK_MONOTONIC)?;
    Ok(Duration::new(now.tv_sec as u64, now.tv_nsec as u32))
}

impl GroupCommit {
    pub fn new() -> Result<Self> {
        let this = Self {
            event: Fd::open("/scheme/event", O_RDWR | O_CREAT | O_CLOEXEC, 0)?,
            time: Fd::open(
                &format!("/scheme/time/{CLOCK_MONOTONIC}"),
                O_RDWR | O_CLOEXEC,
                0,
            )?,
            armed: None,
        };
        this.subscribe(this.time.raw(), EVENT_TIME)?;
        Ok(this)
    }

    pub fn subscribe_socket(&self, socket: &Socket) -> Result<()> {
        self.subscribe(socket.inner().raw(), EVENT_SOCKET)
    }

    fn subscribe(&self, id: usize, data: usize) -> Result<()> {
        self.event.write(&Event {
            id,
            flags: EventFlags::EVENT_READ,
            data,
        })?;
        Ok(())
    }

    fn arm(&mut self, delay: Duration, generation: u64, delays: u32) -> Result<()> {
        let at = now()? + delay;
        self.time.write(&TimeSpec {
            tv_sec: at.as_secs() as _,
            tv_nsec: at.subsec_nanos() as _,
        })?;
        self.armed = Some(Armed {
            generation,
            delays,
            requests: 0,
            at,
        });
        Ok(())
    }

    /// Call after each request, it may have changed the filesystem
    pub fn schedule<D: Disk>(&mut self, fs: &mut FileSystem<D>) {
        if let Some(ref mut armed) = self.armed {
            // `wait` is not called as long as there is always another request
            armed.requests += 1;
            if armed.requests % BUSY_CHECK == 0 && now().map_or(true, |now| now >= armed.at) {
                self.expired(fs);
            }
        } else if fs.needs_sync() {
            if let Err(err) = self.arm(SYNC_DELAY, fs.header.generation(), 0) {
                log::error!("failed to set the sync timer: {err}");
                if let Err(err) = fs.sync() {
                    log::error!("failed to sync: {err}");
                }
            }
        }
    }

    /// Wait until the socket may have a request. Also returns after a signal.
    pub fn wait<D: Disk>(&mut self, fs: &mut FileSystem<D>) -> Result<()> {
        let mut event = Event::default();
        match self.event.read(&mut event) {
            Ok(_) => (),
            Err(err) if err.errno() == EINTR => return Ok(()),
            Err(err) => return Err(Error::new(err.errno())),
        }
        if event.data == EVENT_TIME {
            self.expired(fs);
        }
        Ok(())
    }

    fn expired<D: Disk>(&mut self, fs: &mut FileSystem<D>) {
        let Some(last) = self.armed.take() else {
            return;
        };
        let generation = fs.header.generation();
        let delays = last.delays + 1;
        let idle = generation == last.generation;
        let delay = if !idle && delays < SYNC_DELAYS_MAX {
            SYNC_DELAY
        } else if let Err(err) = fs.sync() {
            log::error!("failed to sync, will retry: {err}");
            RETRY_DELAY
        } else {
            return;
        };
        if let Err(err) = self.arm(delay, generation, delays) {
            // The next request tries again
            log::error!("failed to set the sync timer: {err}");
        }
    }
}
