use redox_scheme::{
    scheme::{SchemeState, SchemeSync},
    RequestKind, Response, SignalBehavior, Socket,
};
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use syscall::error::{EAGAIN, EWOULDBLOCK};

use crate::{Disk, FileSystem, IS_UMT};

use self::{group_commit::GroupCommit, scheme::FileScheme};

mod group_commit;
pub mod resource;
pub mod scheme;

//FIXME: mut callback is not mut
#[allow(unused_mut)]

pub fn mount<D, P, T, F>(
    mut filesystem: FileSystem<D>,
    mountpoint: P,
    mut callback: F,
) -> io::Result<T>
where
    D: Disk,
    P: AsRef<Path>,
    F: FnOnce(&Path) -> T,
{
    let mountpoint = mountpoint.as_ref();

    // Without a timer nothing would sync the last changes, so then every transaction does.
    let mut group_commit = match GroupCommit::new() {
        Ok(group_commit) => Some(group_commit),
        Err(err) => {
            log::warn!("no timer, so no group commit: {err}");
            None
        }
    };
    filesystem.set_group_commit(group_commit.is_some())?;
    let socket = match group_commit {
        Some(ref group_commit) => {
            let socket = Socket::nonblock()?;
            group_commit.subscribe_socket(&socket)?;
            socket
        }
        None => Socket::create()?,
    };

    let scheme_name = format!("{}", mountpoint.display());
    let mounted_path = format!("/scheme/{}", mountpoint.display());

    let mut state = SchemeState::new();
    let mut scheme = FileScheme::new(scheme_name, mounted_path.clone(), filesystem, &socket)?;

    redox_scheme::scheme::register_sync_scheme(
        &socket,
        &format!("{}", mountpoint.display()),
        &mut scheme,
    )?;

    let res = callback(Path::new(&mounted_path));

    let served = serve(&socket, &mut scheme, &mut state, &mut group_commit);

    // R-F19: IS_UMT is process-global and nothing ever cleared it, so a second
    // in-process mount would leave this loop immediately without serving a single
    // request. Clear it now that the unmount it signalled has been honoured.
    IS_UMT.store(0, Ordering::SeqCst);

    // Cleanup on unmount
    scheme.fs.cleanup()?;
    served?;

    Ok(res)
}

/// Serve requests until the unmount
fn serve<D: Disk>(
    socket: &Socket,
    scheme: &mut FileScheme<'_, D>,
    state: &mut SchemeState,
    group_commit: &mut Option<GroupCommit>,
) -> io::Result<()> {
    while IS_UMT.load(Ordering::SeqCst) == 0 {
        if let Some(ref mut group_commit) = group_commit {
            group_commit.schedule(&mut scheme.fs);
        }
        let req = match socket.next_request(SignalBehavior::Restart) {
            Err(err) if matches!(err.errno, EAGAIN | EWOULDBLOCK) => {
                if let Some(ref mut group_commit) = group_commit {
                    group_commit.wait(&mut scheme.fs)?;
                }
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(None) => break,
            Ok(Some(req)) => {
                match req.kind() {
                    RequestKind::Call(r) => r,
                    RequestKind::SendFd(sendfd_request) => {
                        let result = scheme.on_sendfd(&sendfd_request);
                        let response = Response::new(result, sendfd_request);

                        if !socket.write_response(response, SignalBehavior::Restart)? {
                            break;
                        }
                        continue;
                    }
                    RequestKind::OnClose { id } => {
                        scheme.on_close(id);
                        state.on_close(id);
                        continue;
                    }
                    RequestKind::OnDetach { id, pid } => {
                        let Ok(inode) = scheme.inode(id) else {
                            log::warn!("RequestKind::OnDetach with invalid `id`");
                            continue;
                        };
                        state.on_detach(id, inode, pid);
                        continue;
                    }
                    _ => {
                        // TODO: Redoxfs does not yet support asynchronous file IO. It might still make
                        // sense to implement cancellation for huge buffers, e.g. dd bs=1G
                        continue;
                    }
                }
            }
        };
        let response = req.handle_sync(scheme, state);

        if !socket.write_response(response, SignalBehavior::Restart)? {
            break;
        }
    }

    Ok(())
}
