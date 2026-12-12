//! Descriptor-relative file operations for the protected-path snapshot and
//! restore (`docs/sandbox.md`, "Protected paths").

/// A place in the snapshot or restore where a test can pause the supervisor
/// to swap a path, as a call racing the supervisor would.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Site {
    /// A restore found a regular file and is about to read it to compare.
    RestoreCompare,
    /// A restore cleared a name and is about to write the recorded file.
    RestoreReplace,
    /// A restore of a directory is about to reapply its mode.
    RestoreMode,
    /// A restore compared a symlink's target and is about to replace it.
    RestoreSymlink,
    /// A snapshot is about to list a directory.
    SnapshotList,
    /// A snapshot is about to read a file.
    SnapshotRead,
}

/// The pause points. Production calls [`gap::reach`] where a race could
/// land; it compiles to nothing outside tests. A test arms a closure for one
/// [`Site`] and the closure runs once, on the calling thread, at that point.
/// Each race sits between two statements inside one function, so no seam
/// outside the function reaches it.
pub(crate) mod gap {
    use std::path::Path;

    use super::Site;

    /// A pause point in production code: nothing happens.
    #[cfg(not(test))]
    pub(crate) fn reach(_site: Site, _path: &Path) {}

    #[cfg(test)]
    type Hook = Box<dyn FnOnce(&Path)>;

    #[cfg(test)]
    thread_local! {
        static HOOKS: std::cell::RefCell<std::collections::HashMap<Site, Hook>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }

    /// Runs and clears this thread's hook for `site`, if one is armed.
    #[cfg(test)]
    pub(crate) fn reach(site: Site, path: &Path) {
        let hook = HOOKS.with(|hooks| hooks.borrow_mut().remove(&site));
        if let Some(hook) = hook {
            hook(path);
        }
    }

    /// Arms `hook` for `site` on this thread. It fires once; dropping the
    /// returned guard disarms it if it has not.
    #[cfg(test)]
    pub(crate) fn arm(site: Site, hook: impl FnOnce(&Path) + 'static) -> Armed {
        HOOKS.with(|hooks| hooks.borrow_mut().insert(site, Box::new(hook)));
        Armed(site)
    }

    /// Disarms its site on drop.
    #[cfg(test)]
    #[must_use = "the hook is disarmed when this is dropped"]
    pub(crate) struct Armed(Site);

    #[cfg(test)]
    impl Drop for Armed {
        fn drop(&mut self) {
            HOOKS.with(|hooks| hooks.borrow_mut().remove(&self.0));
        }
    }
}
