/// A terminal attached to a test-owned detached hub.
pub(crate) struct DetachedRun {
    pub(crate) run: pty::Run,
    hub: std::sync::Arc<std::sync::Mutex<Option<DetachedHub>>>,
    client: Option<Socket>,
}

impl DetachedRun {
    pub(crate) fn spawn(
        setup: &Setup,
        cols: u16,
        rows: u16,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Self {
        let hub = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (client, _) = connect_detached_hub(setup, &hub);
        let run = pty::Run::spawn(setup, cols, rows, args, env);
        Self { run, hub, client: Some(client) }
    }

    pub(crate) fn stop_hub(&mut self) {
        drop(self.client.take());
        self.hub.lock().unwrap().take().expect("the detached hub started").stop();
    }
}

impl std::ops::Deref for DetachedRun {
    type Target = pty::Run;
    fn deref(&self) -> &Self::Target { &self.run }
}

impl std::ops::DerefMut for DetachedRun {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.run }
}

