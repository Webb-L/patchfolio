use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{
    FileScope, Kind, RefreshQueue, RunBlock, claim_run, current_block, load_preview_images,
    local_link, metadata,
};

#[test]
fn markdown_fences_use_the_matching_platform_interpreter() {
    for (markers, kind, supported) in [
        (&["sh", "shell", "run-sh"][..], Kind::Sh, cfg!(unix)),
        (&["bash", "run-bash"][..], Kind::Bash, cfg!(unix)),
        (&["zsh", "run-zsh"][..], Kind::Zsh, cfg!(unix)),
        (
            &["powershell", "ps1", "run-powershell"][..],
            Kind::PowerShell,
            cfg!(windows),
        ),
    ] {
        for &marker in markers {
            let prefix = "Example\n\n";
            let command = "first\nsecond";
            let source = format!("{prefix}```{marker}\n{command}\n```\n");
            let expected = supported.then(|| RunBlock {
                kind,
                command: command.to_owned(),
                language: Some(marker.into()),
            });
            assert!(current_block(&source, prefix.len()) == expected, "{marker}");
        }
    }
}

#[test]
fn markdown_fences_with_metadata_or_without_commands_are_not_runnable() {
    let marker = if cfg!(windows) {
        "run-powershell"
    } else {
        "run-sh"
    };
    for source in [
        format!("```{marker} info\ninvalid\n```\n"),
        format!("```{marker}\n \n```\n"),
        "```\nplain\n```\n".to_owned(),
        "```python\nplain\n```\n".to_owned(),
        "```shell-session\n$ pwd\n/home\n```\n".to_owned(),
    ] {
        assert!(current_block(&source, 0).is_none(), "{source}");
    }
}

#[test]
fn inline_commands_use_source_byte_offsets_in_nested_markdown() {
    let (marker, kind) = if cfg!(windows) {
        ("run-powershell", Kind::PowerShell)
    } else {
        ("run-sh", Kind::Sh)
    };
    let source = format!(
        "# 标题 `echo heading`\n\n段落 `echo 你好`，空白 `  ` 与转义 \\`escaped\\`。\n\n\
         - `echo list`\n\n| 内容 |\n| --- |\n| `echo table` |\n\n\
         ```text\n`ordinary`\n```\n\n```{marker}\necho fenced\n```\n"
    );
    let dir = tempfile::tempdir().unwrap();
    let (queue, _) = RefreshQueue::channel();
    let scope = FileScope::new(dir.path().to_owned(), Vec::new(), queue).unwrap();
    let commands = metadata(
        &source,
        &scope,
        Path::new("readme.md"),
        &AtomicBool::new(false),
    )
    .commands;
    for text in ["echo heading", "echo 你好", "echo list", "echo table"] {
        let offset = source.find(&format!("`{text}`")).unwrap();
        let expected = RunBlock {
            kind,
            command: text.to_owned(),
            language: None,
        };
        assert!(commands.get(&offset) == Some(&expected), "{text}");
        assert!(current_block(&source, offset) == Some(expected), "{text}");
        assert!(current_block(&source, offset + 1).is_none());
    }
    let fence = source.find(&format!("```{marker}")).unwrap();
    assert_eq!(commands[&fence].command, "echo fenced");
    assert_eq!(commands.len(), 5);
}

#[test]
fn a_runnable_preview_does_not_claim_execution_and_each_claim_is_exclusive() {
    let running = AtomicBool::new(false);
    let valid = AtomicBool::new(true);
    let marker = if cfg!(windows) {
        "run-powershell"
    } else {
        "run-sh"
    };
    let source = format!("```{marker}\nsample\n```");
    let calls = std::cell::Cell::new(0);
    let execute = || {
        if claim_run(&running, &valid) {
            calls.set(calls.get() + 1);
        }
    };
    assert!(current_block(&source, 0).is_some());
    assert_eq!(calls.get(), 0);
    execute();
    execute();
    assert_eq!(calls.get(), 1);
    running.store(false, Ordering::Release);
    valid.store(false, Ordering::Release);
    execute();
    assert_eq!(calls.get(), 1);
}

#[test]
fn local_markdown_links_resolve_within_the_open_root() {
    assert_eq!(
        local_link(Path::new("docs"), "../sample%20file.md#hello"),
        Some(PathBuf::from("sample file.md"))
    );
    for url in [
        "../../outside",
        "/private",
        "//host/share",
        "file:///private",
        "%2Fprivate",
        "..%5Coutside",
        "C%3A/private",
        "%00",
    ] {
        assert!(local_link(Path::new("docs"), url).is_none(), "{url}");
    }
}

#[test]
fn markdown_discovers_and_loads_only_scoped_local_images() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("docs")).unwrap();
    let png = ::image::RgbaImage::from_pixel(8, 4, ::image::Rgba([230, 90, 20, 255]));
    for name in ["inline image.png", "table.png"] {
        png.save(root.join(name)).unwrap();
    }
    let (queue, _) = RefreshQueue::channel();
    let scope = FileScope::new(root.to_owned(), Vec::new(), queue).unwrap();
    let source = "+![direct](../inline%20image.png?v=1)
![repeat][ref]
![remote](https://example.com/image.png)
![outside](../../secret.png)

| Image |
| --- |
| ![cell](../table.png) |

[ref]: ../inline%20image.png
";
    let canceled = AtomicBool::new(false);
    let paths = metadata(source, &scope, Path::new("docs/readme.md"), &canceled).image_paths;
    assert_eq!(
        paths,
        [
            PathBuf::from("inline image.png"),
            PathBuf::from("table.png")
        ]
    );
    let previous = Default::default();
    let mut loading = load_preview_images(&scope, paths.clone(), &previous, &canceled);
    let first = loading.next().expect("first image ready");
    assert_eq!(first.0, paths[0]);
    canceled.store(true, Ordering::Release);
    assert!(loading.next().is_none());
    canceled.store(false, Ordering::Release);
    let images: super::PreviewImages =
        load_preview_images(&scope, paths.clone(), &previous, &canceled).collect();
    for path in &paths {
        let image = images[path].as_ref().expect("decoded local image");
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (8, 4));
        assert_eq!(image.as_bytes(0).unwrap()[..4], [20, 90, 230, 255]);
    }
    std::fs::remove_file(root.join("inline image.png")).unwrap();
    let cached: super::PreviewImages =
        load_preview_images(&scope, paths.clone(), &images, &canceled).collect();
    assert_eq!(cached[&paths[0]], images[&paths[0]]);
}

#[test]
fn markdown_opens_in_preview_unless_locating_source_text() {
    use super::{MarkdownPage, Mode};

    assert!(MarkdownPage::default().mode == Mode::Preview);
    assert!(Mode::for_open(false) == Mode::Preview);
    assert!(Mode::for_open(true) == Mode::Edit);
}
