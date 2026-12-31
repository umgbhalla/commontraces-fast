//! The few things ct needs from the system that take unsafe code. Everything here is safe to call.

use std::cell::Cell;

/// How much a thread matters to the person at the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matters {
    /// They are waiting for it.
    Now,
    /// It can go on beside what they do.
    Later,
}

thread_local! {
    static MATTERS: Cell<Option<Matters>> = const { Cell::new(None) };
}

/// Say how much this thread matters.
pub fn matters(how: Matters) {
    MATTERS.set(Some(how));
    #[cfg(target_vendor = "apple")]
    {
        let class = match how {
            Matters::Now => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            // never BACKGROUND: that can take minutes to be given a core
            Matters::Later => libc::qos_class_t::QOS_CLASS_UTILITY,
        };
        // SAFETY: it takes two plain values and changes only the thread that calls it.
        unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
    }
    #[cfg(target_os = "linux")]
    if how == Matters::Later {
        // On Linux this is the priority of one thread. It can't be raised again without rights.
        let _ = rustix::process::setpriority_process(Some(rustix::thread::gettid()), 10);
    }
}

/// What was last said about this thread, for the threads it starts.
#[must_use]
pub fn how_it_matters() -> Option<Matters> {
    MATTERS.get()
}

/// The most memory this process has had at once, in bytes. 0 where that isn't known.
#[must_use]
pub fn peak_memory() -> u64 {
    #[cfg(unix)]
    {
        let mut said = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: it fills in the struct it is given, for which zeros are fine too.
        let said = unsafe {
            libc::getrusage(libc::RUSAGE_SELF, said.as_mut_ptr());
            said.assume_init()
        };
        let most = u64::try_from(said.ru_maxrss).unwrap_or(0);
        if cfg!(target_vendor = "apple") { most } else { most * 1024 }
    }
    #[cfg(not(unix))]
    0
}

#[cfg(target_vendor = "apple")]
pub use files::Files;

#[cfg(target_vendor = "apple")]
mod files {
    use std::collections::HashMap;
    use std::fs::File;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    use rustix::event::kqueue::{
        Event, EventFilter, EventFlags, UserDefinedFlags, UserFlags, VnodeEvents, kevent, kqueue,
    };

    /// Files that are watched for writes, and for being cut short, renamed or removed.
    pub struct Files {
        queue: OwnedFd,
        /// The files, by the number of their descriptor. A descriptor stays open for as long as it is watched.
        open: Mutex<HashMap<i32, (String, File)>>,
    }

    /// What happened to a file.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Happened {
        pub path: String,
        /// The path may be another file now, or none. It isn't watched any more: watch it again.
        pub moved: bool,
    }

    impl Files {
        pub fn new() -> std::io::Result<Files> {
            let queue = kqueue()?;
            let user = |flags| EventFilter::User { ident: 0, flags, user_flags: UserDefinedFlags::new(0) };
            let wake = Event::new(user(UserFlags::empty()), EventFlags::ADD | EventFlags::CLEAR, ptr::null_mut());
            // SAFETY: a user event has no descriptor.
            unsafe { kevent(&queue, &[wake], &mut [] as &mut [Event], None)? };
            Ok(Files { queue, open: Mutex::default() })
        }

        /// Watch a file. It is opened for events only, which doesn't keep its disk from being ejected.
        pub fn watch(&self, path: &str) -> std::io::Result<()> {
            let file = File::options().read(true).custom_flags(libc::O_EVTONLY).open(Path::new(path))?;
            let fd = file.as_raw_fd();
            let flags = VnodeEvents::WRITE
                | VnodeEvents::EXTEND
                | VnodeEvents::ATTRIBUTES
                | VnodeEvents::DELETE
                | VnodeEvents::RENAME;
            let add = EventFlags::ADD | EventFlags::CLEAR;
            let event = Event::new(EventFilter::Vnode { vnode: fd, flags }, add, ptr::null_mut());
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: the descriptor is open, and is kept in self.open. Closing one takes it out of the queue.
            unsafe { kevent(&self.queue, &[event], &mut [] as &mut [Event], None)? };
            open.insert(fd, (path.to_owned(), file));
            Ok(())
        }

        /// Watch only the ones that keep says to.
        pub fn retain(&self, keep: impl Fn(&str) -> bool) {
            self.open.lock().unwrap_or_else(PoisonError::into_inner).retain(|_, f| keep(&f.0));
        }

        /// Wait for something to happen to a file, for wake, or for the time to be over.
        pub fn wait(&self, timeout: Option<Duration>) -> std::io::Result<Vec<Happened>> {
            let mut events = Vec::with_capacity(64);
            // SAFETY: nothing is added here. What was added before is open, or is out of the queue.
            unsafe { kevent(&self.queue, &[], rustix::buffer::spare_capacity(&mut events), timeout)? };
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            for e in events {
                let EventFilter::Vnode { vnode, flags } = e.filter() else { continue };
                let Some((path, _)) = open.get(&vnode) else { continue };
                let moved = flags.intersects(VnodeEvents::DELETE | VnodeEvents::RENAME);
                out.push(Happened { path: path.clone(), moved });
                if moved {
                    open.remove(&vnode);
                }
            }
            Ok(out)
        }

        /// End a wait on another thread.
        pub fn wake(&self) {
            let user = EventFilter::User { ident: 0, flags: UserFlags::TRIGGER, user_flags: UserDefinedFlags::new(0) };
            let event = Event::new(user, EventFlags::empty(), ptr::null_mut());
            // SAFETY: a user event has no descriptor.
            let _ = unsafe { kevent(&self.queue, &[event], &mut [] as &mut [Event], None) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;

        #[test]
        fn hears_of_every_kind_of_change() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("f");
            let name = path.to_str().unwrap();
            std::fs::write(&path, "one").unwrap();
            let files = Files::new().unwrap();
            assert!(files.watch("/nonexistent/file").is_err());
            files.watch(name).unwrap();
            let next = || {
                let all = files.wait(Some(Duration::from_secs(5))).unwrap();
                assert!(!all.is_empty() && all.iter().all(|h| h.path == name));
                all.iter().any(|h| h.moved)
            };
            let none = || files.wait(Some(Duration::from_millis(20))).unwrap().is_empty();
            assert!(none());
            let mut f = File::options().append(true).open(&path).unwrap();
            f.write_all(b"two").unwrap(); // and it stays open
            assert!(!next());
            f.set_len(2).unwrap();
            assert!(!next() && none());
            std::fs::rename(&path, dir.path().join("g")).unwrap();
            assert!(next());
            std::fs::write(&path, "new").unwrap();
            files.watch(name).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert!(next());
            std::fs::write(&path, "new").unwrap();
            files.watch(name).unwrap();
            files.retain(|_| false);
            std::fs::write(&path, "more").unwrap();
            assert!(none());
            std::thread::scope(|s| {
                s.spawn(|| assert!(files.wait(None).unwrap().is_empty()));
                files.wake();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_says_how_it_matters() {
        assert_eq!(how_it_matters(), None);
        for how in [Matters::Now, Matters::Later] {
            matters(how);
            assert_eq!(how_it_matters(), Some(how));
        }
    }
}
