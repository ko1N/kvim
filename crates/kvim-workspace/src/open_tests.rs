use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use rustix::fs::{OFlags, fcntl_getfl};

use super::{
    OpenRefusal, accept_mode, close_state_directory, create_private_directories,
    open_regular_ambient, replace_private_file,
};
use crate::temp::{TempDir, bounded, make_fifo};

fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path)
        .expect("the entry exists")
        .permissions()
        .mode()
        & 0o7777
}

#[test]
fn no_kind_but_a_regular_file_opens_and_no_open_waits() {
    // The path of a socket has about 100 bytes of room, so the names are short.
    let directory = TempDir::new("sk");
    let fifo = directory.join("pipe");
    make_fifo(&fifo);
    let socket = directory.join("s");
    let _listener = UnixListener::bind(&socket).expect("the path is short enough for a socket");

    let cases: [(PathBuf, bool); 4] = [
        (fifo, false),
        (socket, false),
        (PathBuf::from("/dev/null"), false),
        (directory.path.clone(), true),
    ];
    for (path, is_directory) in cases {
        for write in [false, true] {
            let opened = path.clone();
            let refusal = bounded(move || {
                let mut options = fs::OpenOptions::new();
                options.read(!write).write(write);
                open_regular_ambient(&opened, &mut options).map(drop)
            })
            .expect_err("no such kind is a regular file");
            assert!(
                matches!(
                    (&refusal, is_directory),
                    (OpenRefusal::Directory, true) | (OpenRefusal::Special, false)
                ),
                "{} write={write}: {refusal:?}",
                path.display()
            );
        }
    }
}

#[test]
fn an_opened_file_reads_in_blocking_mode() {
    let directory = TempDir::new("open-blocking");
    let path = directory.write("a.txt", "text\n");

    let (file, _) = open_regular_ambient(&path, fs::OpenOptions::new().read(true))
        .expect("the file is regular");

    let flags = fcntl_getfl(&file).expect("the descriptor is open");
    assert!(!flags.contains(OFlags::NONBLOCK));
}

#[test]
fn private_state_is_closed_to_other_users_also_over_an_older_file() {
    let directory = TempDir::new("private-state");
    // A directory that exists keeps the mode that the user gave it.
    let kept = directory.dir("kept");
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o755)).expect("the test owns it");
    let nested = kept.join("kvim/undo");

    create_private_directories(&nested).expect("the directories are creatable");
    assert_eq!(mode(&kept), 0o755);
    assert_eq!(mode(&kept.join("kvim")), 0o700);
    assert_eq!(mode(&nested), 0o700);

    let file = nested.join("state");
    fs::write(&file, "old").expect("the directory is writable");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("the test owns it");
    replace_private_file(&file, b"new").expect("the file is replaceable");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(fs::read(&file).expect("the file exists"), b"new");
    assert_eq!(
        fs::read_dir(&nested).expect("the directory exists").count(),
        1,
        "no temporary file stays"
    );
}

#[test]
fn a_refused_mode_change_passes_only_where_it_loses_nothing() {
    for (found, asked, passes) in [
        // The entry has the mode already.
        (0o600, 0o600, true),
        (0o755, 0o755, true),
        // A file system without modes ignored the mode of the create.
        (0o755, 0o600, true),
        (0o777, 0o644, true),
        (0o644, 0o600, true),
        // A file system with modes: the entry would be less open than asked.
        (0o600, 0o644, false),
        (0o600, 0o755, false),
        (0o400, 0o600, false),
    ] {
        let refused = Err(io::ErrorKind::PermissionDenied.into());

        let judged = accept_mode(refused, || Ok(found), asked, 0o600);

        assert_eq!(judged.is_ok(), passes, "found {found:o}, asked {asked:o}");
    }
}

#[test]
fn only_the_state_directory_of_kvim_is_closed() {
    let directory = TempDir::new("close-state");
    let state = directory.dir("state");
    let kvim = state.join("kvim");
    fs::create_dir(&kvim).expect("the directory is writable");
    let file = kvim.join("record");
    fs::write(&file, "old").expect("the directory is writable");
    for (path, mode) in [(&state, 0o755), (&kvim, 0o755), (&file, 0o644)] {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("the test owns it");
    }

    close_state_directory(&state);

    assert_eq!(mode(&kvim), 0o700);
    assert_eq!(mode(&state), 0o755);
    assert_eq!(mode(&file), 0o644);
}

#[test]
fn a_bounded_read_refuses_a_longer_file() {
    let directory = TempDir::new("bounded-read");
    let path = directory.write("state", "12345");

    assert_eq!(
        super::read_bounded(&path, 5).expect("the file fits"),
        b"12345"
    );
    let error = super::read_bounded(&path, 4).expect_err("the file is longer");
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
}
