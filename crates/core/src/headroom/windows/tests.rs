use super::*;

fn dir(device: u64, mount_point: Option<&str>, at_mount_root: bool) -> Directory {
    Directory {
        device,
        mount_point: mount_point.map(PathBuf::from),
        at_mount_root,
    }
}

fn counts(is_tmpfs: bool) -> Capacity {
    Capacity {
        total: 100 * 4_096,
        available: 30 * 4_096,
        free: 40 * 4_096,
        is_tmpfs,
    }
}

#[test]
fn samples_managed_and_explicit_devices_once_including_volumes_under_managed() {
    let managed = Path::new(r"C:\synthetic\data\worktrees");
    let nested_vol = managed.join("nested-vol");
    let explicit = Path::new(r"D:\synthetic\extra\checkout");
    let temp = Path::new(r"D:\synthetic\temp");
    let mut explicit_probes = 0;
    let mut measured = Vec::new();
    let result = sample_with(
        managed,
        [
            nested_vol.as_path(),
            Path::new(r"C:\synthetic\data\worktrees\normal"),
            explicit,
            explicit,
            Path::new(r"C:\synthetic\stale"),
            Path::new(r"C:\synthetic\inaccessible"),
            Path::new(r"C:\synthetic\file"),
            Path::new(r"Z:\synthetic\remote"),
            Path::new("relative"),
            Path::new("ssh://host/checkout"),
            Path::new(r"\\host\share\checkout"),
            Path::new("//host/share/checkout"),
        ],
        temp,
        |path| match path.to_str().unwrap() {
            r"C:\synthetic\data\worktrees" => Ok(dir(1, Some(r"C:\"), false)),
            r"C:\synthetic\data\worktrees\nested-vol" => {
                Ok(dir(2, Some(r"C:\synthetic\data\worktrees\nested-vol\"), true))
            }
            r"C:\synthetic\data\worktrees\normal" => Ok(dir(1, Some(r"C:\"), false)),
            r"D:\synthetic\extra\checkout" => {
                explicit_probes += 1;
                Ok(dir(3, Some(r"D:\"), false))
            }
            r"D:\synthetic\temp" => Ok(dir(3, Some(r"D:\"), false)),
            r"Z:\synthetic\remote" => Ok(dir(4, Some(r"Z:\"), false)),
            r"C:\synthetic\stale" => Err(io::ErrorKind::NotFound.into()),
            r"C:\synthetic\inaccessible" => Err(io::ErrorKind::PermissionDenied.into()),
            r"C:\synthetic\file" => Err(io::ErrorKind::NotADirectory.into()),
            _ => panic!("unexpected probe of {}", path.display()),
        },
        |path, mount| {
            if mount == Some(Path::new(r"Z:\")) {
                return None; // Remote drive rejected by GetDriveTypeW.
            }
            measured.push(path.to_owned());
            Some(counts(false))
        },
    );
    assert_eq!(explicit_probes, 1);
    assert_eq!(measured, [managed, nested_vol.as_path(), explicit]);
    assert_eq!(result.len(), 3);
    assert!(
        result
            .iter()
            .all(|v| v.worktrees && v.dedicated_temp.is_none())
    );
    assert_eq!(result[0].worktree_mount, r"C:\");
    assert_eq!(result[1].volume.device, 2);
    assert!(result[2].temporary);
    assert_eq!(result[2].temp_mount, r"D:\");
}

#[test]
fn only_a_missing_managed_directory_falls_back_to_an_existing_ancestor() {
    let managed = Path::new(r"C:\synthetic\data\new\worktrees");
    let ancestor = Path::new(r"C:\synthetic\data");
    for (kind, expected) in [
        (io::ErrorKind::NotFound, Some(ancestor)),
        (io::ErrorKind::PermissionDenied, None),
        (io::ErrorKind::NotADirectory, None),
    ] {
        let mut measured = None;
        let result = sample_with(
            managed,
            [Path::new(r"C:\synthetic\gone\checkout")],
            Path::new(r"C:\synthetic\gone\temp"),
            |path| {
                if path == managed {
                    Err(kind.into())
                } else if path == ancestor {
                    Ok(dir(1, None, false))
                } else {
                    assert!(path == managed.parent().unwrap() || !path.starts_with(ancestor));
                    Err(io::ErrorKind::NotFound.into())
                }
            },
            |path, _| {
                measured = Some(path.to_owned());
                Some(counts(false))
            },
        );
        assert_eq!(measured.as_deref(), expected);
        assert_eq!(result.len(), usize::from(expected.is_some()));
        if let Some(path) = expected {
            assert_eq!(result[0].worktree_mount, path.to_str().unwrap());
            assert!(!result[0].temporary);
        }
    }
}

#[test]
fn dedicated_temp_requires_ramdisk_root_on_its_own_device() {
    let managed = Path::new(r"C:\synthetic\worktrees");
    let temp = Path::new(r"R:\");
    for (at_mount_root, is_ramdisk, used) in [
        (true, true, Some(60 * 4_096)),
        (false, true, None),  // Subdirectory on a RAM disk.
        (true, false, None),  // Ordinary fixed disk root.
    ] {
        let result = sample_with(
            managed,
            [],
            temp,
            |path| {
                if path == managed {
                    Ok(dir(1, Some(r"C:\"), false))
                } else {
                    assert_eq!(path, temp);
                    Ok(dir(2, Some(r"R:\"), at_mount_root))
                }
            },
            |path, _| Some(counts(path == temp && is_ramdisk)),
        );
        assert_eq!(result.len(), 2);
        let sample = &result[1];
        assert!(sample.temporary && !sample.worktrees);
        assert_eq!(sample.volume.is_tmpfs, Some(is_ramdisk));
        assert_eq!(
            sample.dedicated_temp,
            used.map(|bytes| DedicatedTemp {
                used_bytes: Some(bytes)
            })
        );
        assert_eq!(sample.volume.available_bytes, 30 * 4_096);
        assert_eq!(sample.temp_mount, r"R:\");
    }
}

#[test]
fn labels_preserve_windows_separators_strip_verbatim_and_escape_hidden_chars() {
    assert_eq!(label(Path::new(r"\\?\C:\")), r"C:\");
    assert_eq!(label(Path::new(r"C:\Users\alice\worktrees")), r"C:\Users\alice\worktrees");
    assert_eq!(
        label(Path::new("C:\\temp\n\u{202e}é\x1b")),
        r"C:\temp\n\u{202e}é\u{1b}"
    );
}

#[test]
fn unavailable_used_bytes_do_not_turn_into_zero_usage() {
    let mut fs = counts(true);
    fs.free = fs.total + 1;
    assert_eq!(fs.used_bytes(), None);
    fs.total = 0;
    fs.free = 0;
    assert_eq!(fs.used_bytes(), None);
}

#[test]
fn win32_metadata_samples_synthetic_directories() {
    let root = std::env::temp_dir().join(format!("t3-headroom-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let managed = root.join("worktrees");
    let temp = root.join("temp");
    std::fs::create_dir(&managed).unwrap();
    std::fs::create_dir(&temp).unwrap();

    let result = sample(&managed, [root.join("gone").as_path()], &temp);

    std::fs::remove_dir(&temp).unwrap();
    std::fs::remove_dir(&managed).unwrap();
    std::fs::remove_dir(&root).unwrap();
    assert_eq!(result.len(), 1);
    assert!(result[0].worktrees && result[0].temporary);
    assert!(result[0].volume.total_bytes > 0);
    assert!(result[0].volume.available_bytes <= result[0].volume.total_bytes);
    assert_eq!(result[0].volume.is_tmpfs, Some(false));
    assert!(result[0].dedicated_temp.is_none());
    assert!(!result[0].worktree_mount.is_empty());
}
