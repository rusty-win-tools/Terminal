use crate::{
    grid::{Action, Picture, Screen, Size},
    keys::{self, Paste},
    pty::{self, Launch},
};
use alacritty_terminal::{grid::Scroll, vte::ansi::CursorShape};
use anyhow::{Result, ensure};
use std::{
    io::{self, Read, Write},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

struct Shared {
    screen: Mutex<Screen>,
    ready: AtomicBool,
    activity: AtomicBool,
    stop: AtomicBool,
    notice: Mutex<Option<String>>,
}

impl Shared {
    fn screen(&self) -> MutexGuard<'_, Screen> {
        self.screen
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn run(
        &self,
        launch: Launch,
        mut size: Size,
        writes: Receiver<Vec<u8>>,
        replies: SyncSender<Vec<u8>>,
        sizes: Receiver<Size>,
    ) -> io::Result<u32> {
        let (control, mut reader, mut writer) = pty::open(launch, size)?;
        // ConPTY resize and shutdown may block on pipe I/O. Keep both pipes
        // draining independently, with no grid lock held across those calls.
        let result = thread::scope(|scope| -> io::Result<u32> {
            let (failed, errors) = mpsc::channel();
            let read_failure = failed.clone();
            let respond = replies.clone();
            thread::Builder::new()
                .name("ConPTY output".into())
                .spawn_scoped(scope, move || {
                    let mut bytes = [0; 8192];
                    let error = loop {
                        match reader.read(&mut bytes) {
                            Ok(0) => break io::ErrorKind::UnexpectedEof.into(),
                            Ok(count) => {
                                let reply = self.screen().feed(&bytes[..count]);
                                self.activity.store(true, Ordering::Release);
                                if !reply.is_empty() {
                                    let _ = respond.try_send(reply);
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) => break e,
                        }
                    };
                    let _ = read_failure.send(error);
                })?;
            thread::Builder::new()
                .name("ConPTY input".into())
                .spawn_scoped(scope, move || {
                    while !self.stop.load(Ordering::Acquire) {
                        match writes.recv_timeout(Duration::from_millis(50)) {
                            Ok(bytes) => {
                                if let Err(error) = writer.write_all(&bytes) {
                                    let _ = failed.send(error);
                                    break;
                                }
                            }
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                })?;
            self.ready.store(true, Ordering::Release);
            let mut monitor = || -> io::Result<u32> {
                while !self.stop.load(Ordering::Acquire) {
                    if let Some(code) = control.exit_code()? {
                        return Ok(code);
                    }
                    if let Ok(error) = errors.try_recv() {
                        thread::sleep(Duration::from_millis(50));
                        return control.exit_code()?.ok_or(error);
                    }
                    let reply = self.screen().flush_sync(false);
                    if !reply.is_empty() {
                        let _ = replies.try_send(reply);
                    }
                    match sizes.recv_timeout(Duration::from_millis(25)) {
                        Ok(first) => {
                            let requested = sizes.try_iter().last().unwrap_or(first);
                            if requested != size {
                                self.screen().resize(requested);
                                if let Err(error) = control.resize(requested) {
                                    self.screen().resize(size);
                                    *self.notice.lock().unwrap() =
                                        Some(format!("Cannot resize this console: {error}"));
                                } else {
                                    size = requested;
                                }
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                Ok(0)
            };
            let result = monitor();
            self.stop.store(true, Ordering::Release);
            // Closing the private job unblocks the pipes before the scope joins.
            drop(control);
            result
        });
        self.screen().flush_sync(true);
        result
    }
}

pub struct Console {
    shared: Arc<Shared>,
    writes: SyncSender<Vec<u8>>,
    sizes: SyncSender<Size>,
    worker: Option<JoinHandle<io::Result<u32>>>,
    ended: Option<String>,
    latest: Option<Picture>,
}

impl Console {
    pub fn open(
        launch: Launch,
        size: Size,
        history: usize,
        cursor: CursorShape,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            screen: Mutex::new(Screen::new(size, history, cursor)),
            ready: AtomicBool::new(false),
            activity: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            notice: Mutex::default(),
        });
        let (writes, input) = mpsc::sync_channel(128);
        let (sizes, resize) = mpsc::sync_channel(16);
        let replies = writes.clone();
        let worker_state = shared.clone();
        let worker = thread::Builder::new()
            .name("Terminal tab".into())
            .spawn(move || worker_state.run(launch, size, input, replies, resize))?;
        Ok(Self {
            shared,
            writes,
            sizes,
            worker: Some(worker),
            ended: None,
            latest: None,
        })
    }

    pub fn live(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }

    pub fn status(&mut self) -> &str {
        if !self.live()
            && let Some(worker) = self.worker.take()
        {
            self.ended = Some(match worker.join() {
                Ok(Ok(code)) => format!("Exited · code {code}"),
                Ok(Err(error)) => format!("Terminal unavailable: {error}"),
                Err(_) => "The terminal worker stopped unexpectedly.".into(),
            });
        }
        self.ended.as_deref().unwrap_or_else(|| {
            if self.shared.ready.load(Ordering::Acquire) {
                "Running"
            } else {
                "Starting…"
            }
        })
    }

    pub fn activity(&self, active: bool) -> bool {
        if active {
            self.shared.activity.store(false, Ordering::Release);
            false
        } else {
            self.shared.activity.load(Ordering::Acquire)
        }
    }

    pub fn notice(&self) -> Option<String> {
        self.shared.notice.lock().unwrap().take()
    }

    pub fn picture(&mut self, force: bool) -> Option<&Picture> {
        let next = self.shared.screen().picture();
        if next.is_some() {
            self.latest = next;
        } else if !force {
            return None;
        }
        self.latest.as_ref()
    }

    pub fn resize(&self, size: Size) -> Result<()> {
        if self.live() {
            ensure!(
                self.sizes.try_send(size).is_ok(),
                "The shell is busy. Retry resizing."
            );
        } else {
            self.shared.screen().resize(size);
        }
        Ok(())
    }

    pub fn view(&self, action: Action, scroll: i32) {
        let mut screen = self.shared.screen();
        if scroll != 0 {
            screen.apply(Action::Scroll(Scroll::Delta(scroll)));
        }
        screen.apply(action);
    }

    pub fn copy(&self, interrupt: bool) -> Result<Option<String>> {
        let mut screen = self.shared.screen();
        if let Some(text) = screen.selected_text() {
            screen.apply(Action::ClearSelection);
            ensure!(!text.is_empty(), "No text in the selection.");
            return Ok(Some(text));
        }
        drop(screen);
        ensure!(interrupt, "Select text to copy first.");
        self.write(vec![3])?;
        Ok(None)
    }

    pub fn paste(&self, paste: Paste) -> Result<()> {
        let mode = self.shared.screen().mode();
        self.write(paste.encode(mode))
    }

    pub fn key(&self, code: u16, shift: bool, ctrl: bool, alt: bool) -> Result<()> {
        let mode = self.shared.screen().mode();
        self.write(keys::key(code, shift, ctrl, alt, mode)?)
    }

    pub fn character(&self, text: &str, alt: bool) -> Result<()> {
        self.write(keys::typed(text, alt)?)
    }

    fn write(&self, bytes: Vec<u8>) -> Result<()> {
        ensure!(
            self.live() && self.shared.ready.load(Ordering::Acquire),
            "This shell is not accepting input."
        );
        ensure!(
            self.writes.try_send(bytes).is_ok(),
            "The shell is busy. Input was not sent."
        );
        self.shared.screen().on_input();
        Ok(())
    }

    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
