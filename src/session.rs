use crate::{
    grid::{Action, Picture, Screen, Size},
    input::Paste,
    pty::{self, Controller, Launch},
};
use alacritty_terminal::vte::ansi::CursorShape;
use pulse_ui::{Latest, egui::Context};
use std::{
    fs::File,
    io::{self, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub enum Status {
    Starting,
    Running,
    Exited(u32),
    Failed(String),
    Closing,
}

impl Status {
    pub fn live(&self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

pub enum Command {
    Input(Vec<u8>),
    Paste(Paste),
    Copy { interrupt_if_empty: bool },
    Resize(Size),
    View(Action),
    Wake,
}

pub struct Client {
    commands: SyncSender<Command>,
    pub output: Arc<Output>,
    worker: JoinHandle<()>,
}

pub struct Output {
    pub picture: Arc<Latest<Picture>>,
    pub status: Arc<Latest<Status>>,
    pub clipboard: Arc<Latest<String>>,
    pub notice: Arc<Latest<String>>,
    visible: AtomicBool,
    stop: AtomicBool,
}

impl Client {
    pub fn start(
        ctx: &Context,
        launch: Launch,
        size: Size,
        history: usize,
        cursor: CursorShape,
    ) -> io::Result<Self> {
        let (commands, receive) = mpsc::sync_channel(128);
        let output = Arc::new(Output {
            picture: Latest::new(ctx),
            status: Latest::new(ctx),
            clipboard: Latest::new(ctx),
            notice: Latest::new(ctx),
            visible: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        });
        let worker_output = output.clone();
        let worker = thread::Builder::new()
            .name("Terminal".into())
            .spawn(move || worker_output.run(receive, launch, size, history, cursor))?;
        Ok(Self {
            commands,
            output,
            worker,
        })
    }

    pub fn send(&self, command: Command) -> bool {
        if self.commands.try_send(command).is_ok() {
            true
        } else {
            self.output
                .notice
                .post("The terminal is not accepting input. Try again.".into());
            false
        }
    }

    pub fn visible(&self, visible: bool) {
        if self.output.visible.swap(visible, Ordering::Relaxed) != visible && visible {
            let _ = self.commands.try_send(Command::Wake);
        }
    }

    pub fn stop(&self) {
        self.output.stop.store(true, Ordering::Release);
        let _ = self.commands.try_send(Command::Wake);
    }

    pub fn finished(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Output {
    fn run(
        &self,
        commands: Receiver<Command>,
        launch: Launch,
        size: Size,
        history: usize,
        cursor: CursorShape,
    ) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let (control, reader, mut writer) = match pty::open(launch, size) {
            Ok(handles) => handles,
            Err(error) => {
                self.status
                    .post(Status::Failed(format!("Cannot open this shell: {error}")));
                return;
            }
        };
        let screen = Mutex::new(Screen::new(size, history, cursor));
        // ConPTY can block on either pipe during resize or close. Keep the two I/O
        // directions independent and never hold the grid lock across a native call.
        let result = thread::scope(|scope| -> io::Result<u32> {
            let (write, writes) = mpsc::sync_channel::<Vec<u8>>(128);
            let (fail, failures) = mpsc::channel();
            let screen = &screen;
            let replies = write.clone();
            let read_error = fail.clone();
            thread::Builder::new()
                .name("ConPTY output".into())
                .spawn_scoped(scope, move || {
                    let error = read_loop(reader, screen, &replies);
                    let _ = read_error.send(error);
                })?;
            thread::Builder::new()
                .name("ConPTY input".into())
                .spawn_scoped(scope, move || {
                    for bytes in writes {
                        if let Err(error) = writer.write_all(&bytes) {
                            let _ = fail.send(error);
                            break;
                        }
                    }
                })?;
            self.status.post(Status::Running);
            self.monitor(control, screen, &commands, &write, failures, size)
        });

        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let mut screen = screen.into_inner().unwrap();
        screen.flush_sync(true);
        self.present(&mut screen);
        self.status.post(match result {
            Ok(code) => Status::Exited(code),
            Err(error) => Status::Failed(format!("The terminal connection ended: {error}")),
        });
        // An exited tab is a read-only terminal, not an abandoned child process.
        while let Ok(command) = commands.recv() {
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            self.dispatch(&mut screen, command, None);
            self.present(&mut screen);
        }
    }

    fn monitor(
        &self,
        control: Controller,
        screen: &Mutex<Screen>,
        commands: &Receiver<Command>,
        write: &SyncSender<Vec<u8>>,
        failures: Receiver<io::Error>,
        mut size: Size,
    ) -> io::Result<u32> {
        while !self.stop.load(Ordering::Acquire) {
            if let Some(code) = control.exit_code()? {
                return Ok(code);
            }
            if let Ok(error) = failures.try_recv() {
                // Pipe EOF can arrive just before the process handle is signalled.
                thread::sleep(Duration::from_millis(50));
                return control.exit_code()?.ok_or(error);
            }
            let delay = if self.visible.load(Ordering::Relaxed) {
                16
            } else {
                150
            };
            let first = match commands.recv_timeout(Duration::from_millis(delay)) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            let mut requested = size;
            {
                let mut screen = screen.lock().unwrap();
                let reply = screen.flush_sync(false);
                if !reply.is_empty() {
                    let _ = write.try_send(reply);
                }
                for command in first.into_iter().chain(commands.try_iter().take(127)) {
                    if let Command::Resize(new) = command {
                        requested = new;
                    } else {
                        self.dispatch(&mut screen, command, Some(write));
                    }
                }
                if size != requested {
                    // Programs can begin redrawing before ResizePseudoConsole returns.
                    screen.resize(requested);
                }
                self.present(&mut screen);
            }
            if size != requested {
                if let Err(error) = control.resize(requested) {
                    screen.lock().unwrap().resize(size);
                    self.notice
                        .post(format!("Could not resize the console: {error}"));
                } else {
                    size = requested;
                }
            }
        }
        Ok(0)
    }

    fn present(&self, screen: &mut Screen) {
        if let Some(frame) = screen.picture() {
            self.picture.post(frame);
        }
    }

    fn dispatch(&self, screen: &mut Screen, command: Command, write: Option<&SyncSender<Vec<u8>>>) {
        let bytes = match command {
            Command::Input(bytes) => bytes,
            Command::Paste(text) => text.encode(screen.mode()),
            Command::Copy { interrupt_if_empty } => {
                if let Some(text) = screen.selected_text() {
                    if !text.is_empty() {
                        self.clipboard.post(text);
                    } else {
                        self.notice.post("No text in the selection.".into());
                    }
                    screen.apply(Action::ClearSelection);
                    return;
                }
                if !interrupt_if_empty {
                    self.notice
                        .post("Select terminal text to copy first.".into());
                    return;
                }
                vec![3]
            }
            Command::View(action) => return screen.apply(action),
            Command::Resize(size) => return screen.resize(size),
            Command::Wake => return,
        };
        if let Some(write) = write {
            if write.try_send(bytes).is_ok() {
                screen.on_input();
            } else {
                self.notice
                    .post("Input was not sent. The shell is busy or has closed.".into());
            }
        } else {
            self.notice
                .post("The shell has exited. Open a new tab to type.".into());
        }
    }
}

fn read_loop(mut reader: File, screen: &Mutex<Screen>, replies: &SyncSender<Vec<u8>>) -> io::Error {
    let mut bytes = [0; 8192];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => return io::ErrorKind::UnexpectedEof.into(),
            Ok(count) => {
                let reply = screen.lock().unwrap().feed(&bytes[..count]);
                if !reply.is_empty() {
                    let _ = replies.try_send(reply);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, time::Instant};

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn noninteractive_echo_drains_before_exit_and_remains_selectable() {
        let dir = std::env::current_dir()
            .unwrap()
            .join("src")
            .join(format!("echo & exit {}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let fixture = Fixture(dir);
        let client = Client::start(
            &Context::default(),
            Launch::echo(fixture.0.clone()),
            Size::new(80, 20, 8, 16),
            100,
            CursorShape::Beam,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match client.output.status.take() {
                Some(Status::Failed(error)) => panic!("{error}"),
                Some(Status::Exited(code)) => {
                    assert_eq!(code, 0);
                    break;
                }
                _ => {}
            }
            assert!(Instant::now() < deadline, "ConPTY did not shut down");
            thread::sleep(Duration::from_millis(10));
        }
        client.send(Command::View(Action::SelectAll));
        client.send(Command::Copy {
            interrupt_if_empty: false,
        });
        loop {
            if let Some(text) = client.output.clipboard.take() {
                assert!(text.contains("Rusty-ConPTY-ok"), "missing final output");
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        client.stop();
        while !client.finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }
}
