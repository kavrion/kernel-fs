//! Inline procfs unit tests (fdinfo and login metadata).

use super::*;

#[cfg(test)]
mod fdinfo_tests {
    use super::*;
    use kernel_abi::flags::OpenFlags;

    struct Mock;

    static MOCK: Mock = Mock;

    impl ProcBackend for Mock {
        fn uptime_ticks(&self) -> u64 {
            0
        }

        fn meminfo(&self) -> Vec<u8> {
            Vec::new()
        }

        fn mounts(&self) -> Vec<u8> {
            Vec::new()
        }

        fn process_ids(&self) -> Vec<u64> {
            alloc::vec![7]
        }

        fn process(&self, _pid: u64) -> Option<ProcProcess> {
            None
        }

        fn process_fds(&self, pid: u64) -> Vec<u64> {
            if pid == 7 {
                alloc::vec![0, 3, 9]
            } else {
                Vec::new()
            }
        }

        fn fdinfo(&self, pid: u64, fd: u64) -> Option<ProcFdInfo> {
            match (pid, fd) {
                (7, 0) => Some(ProcFdInfo {
                    pos: 0,
                    flags: OpenFlags::RDONLY.bits(),
                    mnt_id: 11,
                    ino: 1,
                    pid: None,
                }),
                (7, 3) => Some(ProcFdInfo {
                    pos: 42,
                    flags: OpenFlags::RDWR.bits() | OpenFlags::CLOEXEC.bits(),
                    mnt_id: 17,
                    ino: 99,
                    pid: None,
                }),
                _ => None,
            }
        }

        fn self_pid(&self) -> u64 {
            7
        }

        fn readlink(&self, _pid: u64, _name: &str) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn fdinfo_text_matches_the_linux_field_layout() {
        let info = ProcFdInfo {
            pos: 42,
            flags: 0o2000002,
            mnt_id: 17,
            ino: 99,
            pid: None,
        };
        assert_eq!(
            fdinfo_text(&info),
            b"pos:\t42\nflags:\t02000002\nmnt_id:\t17\nino:\t99\n"
        );

        let pidfd = ProcFdInfo {
            pos: 0,
            flags: OpenFlags::RDWR.bits(),
            mnt_id: 17,
            ino: 7,
            pid: Some(7),
        };
        assert_eq!(
            fdinfo_text(&pidfd),
            b"pos:\t0\nflags:\t02\nmnt_id:\t17\nino:\t7\nPid:\t7\n"
        );
    }

    #[test]
    fn fdinfo_entries_list_only_open_descriptors_with_metadata() {
        let entries = fdinfo_entries_with(&MOCK, ProcPid::Fixed(7)).expect("entries");
        assert_eq!(entries[0].name, ".");
        assert_eq!(entries[0].ino, Ino::new(pid_ino(7) + FDINFO_DIR_OFFSET));
        assert_eq!(entries[1].name, "..");
        assert_eq!(entries[1].ino, Ino::new(pid_ino(7)));

        let names: Vec<&str> = entries[2..]
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["0", "3"]);
        let fd3 = entries
            .iter()
            .find(|entry| entry.name == "3")
            .expect("fd 3");
        assert_eq!(fd3.file_type, FileType::File);
        assert_eq!(fd3.ino, Ino::new(pid_ino(7) + FDINFO_FILE_OFFSET + 3));
    }

    #[test]
    fn fdinfo_lookup_reports_missing_descriptors_as_not_found() {
        let node = fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "3").expect("fd 3");
        assert_eq!(node.file_type(), FileType::File);
        assert_eq!(node.mode(), Mode::new(FILE_MODE));

        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "9").err(),
            Some(KernelError::NotFound)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "x").err(),
            Some(KernelError::NotFound)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "").err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(8), "3").err(),
            Some(KernelError::NotFound)
        );
        assert!(fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "0").is_ok());
    }

    #[test]
    fn fdinfo_content_uses_the_backend_snapshot() {
        let content = fdinfo_content_with(&MOCK, ProcPid::Fixed(7), 3).expect("fd 3 content");
        assert_eq!(
            content,
            b"pos:\t42\nflags:\t02000002\nmnt_id:\t17\nino:\t99\n"
        );
        assert_eq!(fdinfo_content_with(&MOCK, ProcPid::Fixed(7), 9), None);
        assert_eq!(fdinfo_content_with(&MOCK, ProcPid::Fixed(8), 3), None);
    }
}

#[cfg(test)]
mod login_node_tests {
    use super::*;

    fn read_all(node: Node) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            let mut chunk = [0u8; 32];
            let read = node.read(offset, &mut chunk).expect("read");
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            offset += read as u64;
        }
        bytes
    }

    fn process_node(pid: u64, file: ProcessFile) -> Node {
        Node::ProcessFile {
            pid: ProcPid::Fixed(pid),
            file,
        }
    }

    fn inode(node: Node) -> ProcNode {
        ProcNode { node }
    }

    #[test]
    fn uid_map_matches_initial_namespace_layout() {
        let node = process_node(9001, ProcessFile::UidMap);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o444));
        assert_eq!(node.size(), 33);
        let content = read_all(node);
        assert_eq!(content, UID_MAP);
        assert_eq!(content, b"         0          0 4294967295\n");
        assert_eq!(
            node.write(0, b"x").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
    }

    #[test]
    fn limits_match_the_kernel_rlimit_table() {
        let node = process_node(9002, ProcessFile::Limits);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o444));
        let text = String::from_utf8(read_all(node)).expect("utf-8 limits");
        assert!(text.starts_with("Limit "));
        assert!(text.contains("Max open files"));
        assert!(text.contains("512"));
        assert!(text.contains("Max stack size"));
        assert!(text.contains("8388608"));
        assert!(text.contains("Max processes"));
        assert!(text.len() > 512);
    }

    #[test]
    fn loginuid_accepts_the_pam_read_truncate_write_sequence() {
        let pid = 9010;
        let node = process_node(pid, ProcessFile::LoginUid);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o644));
        assert_eq!(read_all(node), b"4294967295");
        assert_eq!(inode(node).truncate(0), Ok(()));
        assert_eq!(node.write(0, b"0"), Ok(1));
        assert_eq!(read_all(node), b"0");
        assert_eq!(node.write(0, b"1000\n"), Ok(5));
        assert_eq!(read_all(node), b"1000");
        // Another PID still reports the unset value.
        assert_eq!(
            read_all(process_node(pid + 1, ProcessFile::LoginUid)),
            b"4294967295"
        );
        assert_eq!(
            node.write(0, b"not-a-uid").unwrap_err(),
            KernelError::InvalidArgument
        );
        assert_eq!(node.write(0, b"-1"), Ok(2));
        assert_eq!(read_all(node), b"4294967295");
        assert_eq!(inode(node).truncate(1), Err(KernelError::Abi(Errno::EROFS)));
    }

    #[test]
    fn other_process_files_remain_read_only() {
        let node = process_node(9020, ProcessFile::UidMap);
        assert_eq!(
            inode(node).truncate(0).unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
        let version = Node::StaticFile(StaticFile::Version);
        assert_eq!(
            version.write(0, b"x").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
    }
}
