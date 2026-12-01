use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{
    BlockNode, FileScope, RefreshQueue, RunBlock, blocks, claim_run, current_block,
    load_preview_images, local_link, metadata, visit,
};

#[test]
fn markdown_marks_only_exact_platform_fences_as_runnable() {
    let marker = if cfg!(windows) {
        "run-powershell"
    } else {
        "run-sh"
    };
    let source = format!(
        "```sh\nplain\n```\n\n```{marker} info\ninvalid\n```\n\n```{marker}\nfirst\nsecond\n```\n"
    );
    let mut commands = Vec::new();
    visit(&blocks(&source), &mut |block| {
        if let BlockNode::Custom { node, .. } = block {
            let range = node.source_range().unwrap();
            let run = node.data::<RunBlock>().unwrap();
            commands.push((range.start, run.command.clone()));
        }
    });
    assert_eq!(
        commands,
        vec![(
            source.rfind(&format!("```{marker}\n")).unwrap(),
            "first\nsecond".to_owned()
        )]
    );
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
    let images = load_preview_images(&scope, paths.clone(), &Default::default(), &canceled)
        .expect("active preview");
    for path in &paths {
        let image = images[path].as_ref().expect("decoded local image");
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (8, 4));
        assert_eq!(image.as_bytes(0).unwrap()[..4], [20, 90, 230, 255]);
    }
    std::fs::remove_file(root.join("inline image.png")).unwrap();
    let cached = load_preview_images(&scope, paths.clone(), &images, &canceled).unwrap();
    assert_eq!(cached[&paths[0]], images[&paths[0]]);
    canceled.store(true, Ordering::Release);
    assert!(load_preview_images(&scope, paths, &images, &canceled).is_none());
}
