use crate::grid::Size;
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::GetDriveTypeW,
    System::{
        Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Pipes::CreatePipe,
        SystemInformation::GetSystemDirectoryW,
        Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute, WaitForSingleObject,
        },
        WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
    },
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Profile {
    #[default]
    Cmd,
    WindowsPowerShell,
    Pwsh,
}

impl Profile {
    pub const ALL: [Self; 3] = [Self::Cmd, Self::WindowsPowerShell, Self::Pwsh];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cmd => "Command Prompt",
            Self::WindowsPowerShell => "Windows PowerShell",
            Self::Pwsh => "PowerShell 7",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::WindowsPowerShell => "Win PS",
            Self::Pwsh => "pwsh",
        }
    }

    pub fn installed(self) -> Option<Installed> {
        let path = match self {
            Self::Cmd => system_directory()?.join("cmd.exe"),
            Self::WindowsPowerShell => {
                system_directory()?.join(r"WindowsPowerShell\v1.0\powershell.exe")
            }
            Self::Pwsh => {
                let standard = env::var_os("ProgramFiles")
                    .map(|root| PathBuf::from(root).join(r"PowerShell\7"));
                let search = env::var_os("PATH").unwrap_or_default();
                standard
                    .into_iter()
                    .chain(env::split_paths(&search))
                    .filter(|dir| {
                        local_drive(dir)
                            && !dir
                                .file_name()
                                .is_some_and(|name| name.eq_ignore_ascii_case("WindowsApps"))
                    })
                    .map(|dir| dir.join("pwsh.exe"))
                    .find(|file| file.is_file())?
            }
        };
        path.is_file().then_some(Installed {
            profile: self,
            path,
        })
    }
}

fn system_directory() -> Option<PathBuf> {
    let mut dir = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    (len > 0 && len < dir.len()).then(|| OsString::from_wide(&dir[..len]).into())
}

pub fn local_drive(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    path.is_absolute()
        && matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE
        )
}

#[derive(Clone)]
pub struct Installed {
    pub profile: Profile,
    pub path: PathBuf,
}

pub struct Launch {
    executable: PathBuf,
    arguments: &'static str,
    directory: PathBuf,
    pwsh: bool,
}

impl Installed {
    pub fn launch(&self, directory: PathBuf) -> Launch {
        // Fixed startup switches only. Never put a directory, clipboard text or user input in this command.
        const PS: &str = r#"-NoLogo -NoProfile -NoExit -Command "try { if (-not (Get-Module PSReadLine)) { Import-Module ($PSHOME + '\Modules\PSReadLine\PSReadLine.psd1') -ErrorAction Stop }; PSReadLine\Set-PSReadLineOption -HistorySaveStyle SaveNothing -ErrorAction Stop } catch { Remove-Module PSReadLine -Force -ErrorAction SilentlyContinue }""#;
        Launch {
            executable: self.path.clone(),
            arguments: if self.profile == Profile::Cmd {
                "/d"
            } else {
                PS
            },
            directory,
            pwsh: self.profile == Profile::Pwsh,
        }
    }
}

#[cfg(test)]
impl Launch {
    pub fn echo(directory: PathBuf) -> Self {
        Self {
            executable: system_directory().unwrap().join("cmd.exe"),
            arguments: r#"/d /q /c "echo Rusty-ConPTY-ok&exit /b 0""#,
            directory,
            pwsh: false,
        }
    }
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut result: Vec<_> = value.encode_wide().collect();
    if result.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid path"));
    }
    result.push(0);
    Ok(result)
}

fn pwsh_environment() -> Vec<u16> {
    // Per-child overrides, not global environment changes.
    let mut vars: Vec<_> = env::vars_os().collect();
    for (key, value) in [
        ("POWERSHELL_TELEMETRY_OPTOUT", "1"),
        ("POWERSHELL_UPDATECHECK", "Off"),
    ] {
        vars.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
        vars.push((key.into(), value.into()));
    }
    vars.sort_by_cached_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in vars {
        block.extend(name.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn check_hr(hr: i32) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(format!("ConPTY error 0x{hr:08X}")))
    } else {
        Ok(())
    }
}

fn coord(size: Size) -> COORD {
    COORD {
        X: size.cols as i16,
        Y: size.rows as i16,
    }
}

fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), 0))?;
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

fn private_job() -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
    }
    Ok(job)
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes);
            if bytes == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut data = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            check(InitializeProcThreadAttributeList(
                data.as_mut_ptr().cast(),
                2,
                0,
                &mut bytes,
            ))?;
            Ok(Self(data))
        }
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.ptr()) }
    }
}

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        unsafe { ClosePseudoConsole(self.0) }
    }
}

pub struct Controller {
    // Drop in order: terminate only this tab's job, then close ConPTY while its reader drains.
    _job: OwnedHandle,
    console: Console,
    process: OwnedHandle,
}

impl Controller {
    pub fn resize(&self, size: Size) -> io::Result<()> {
        check_hr(unsafe { ResizePseudoConsole(self.console.0, coord(size)) })
    }

    pub fn exit_code(&self) -> io::Result<Option<u32>> {
        let handle = self.process.as_raw_handle();
        unsafe {
            match WaitForSingleObject(handle, 0) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    check(GetExitCodeProcess(handle, &mut code))?;
                    Ok(Some(code))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

pub fn open(launch: Launch, size: Size) -> io::Result<(Controller, File, File)> {
    if !local_drive(&launch.directory) || !launch.directory.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose an existing folder on a local drive, not a network path.",
        ));
    }
    let directory = wide(launch.directory.as_os_str())?;
    let exe = wide(launch.executable.as_os_str())?;
    let mut command = OsString::from("\"");
    command.push(&launch.executable);
    command.push("\" ");
    command.push(launch.arguments);
    let mut command = wide(&command)?;
    let environment = launch.pwsh.then(pwsh_environment);
    let job = private_job()?;
    let job_handle = job.as_raw_handle();
    let (input, writer) = pipe()?;
    let (reader, output) = pipe()?;
    let mut console = 0;
    check_hr(unsafe {
        CreatePseudoConsole(
            coord(size),
            input.as_raw_handle(),
            output.as_raw_handle(),
            0,
            &mut console,
        )
    })?;
    let console = Console(console);
    let mut attributes = Attributes::new()?;
    // Unlike most attributes, PSEUDOCONSOLE takes the handle itself. JOB_LIST assigns
    // the process atomically, so no shell code can run before the job owns it.
    unsafe {
        check(UpdateProcThreadAttribute(
            attributes.ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            console.0 as _,
            size_of::<HPCON>(),
            null_mut(),
            null(),
        ))?;
        check(UpdateProcThreadAttribute(
            attributes.ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            (&raw const job_handle).cast(),
            size_of::<HANDLE>(),
            null_mut(),
            null(),
        ))?;
    }
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            // Null stdio slots keep redirected handles from the parent out of the pseudoconsole.
            dwFlags: STARTF_USESTDHANDLES,
            ..Default::default()
        },
        lpAttributeList: attributes.ptr(),
    };
    let mut process = PROCESS_INFORMATION::default();
    unsafe {
        check(CreateProcessW(
            exe.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            environment
                .as_ref()
                .map_or(null(), |block| block.as_ptr().cast()),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        ))?;
        drop(OwnedHandle::from_raw_handle(process.hThread));
        let process = OwnedHandle::from_raw_handle(process.hProcess);
        Ok((
            Controller {
                _job: job,
                console,
                process,
            },
            reader,
            writer,
        ))
    }
}
