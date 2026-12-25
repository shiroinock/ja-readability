use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::ValueEnum;
use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, point, px};
use lievre_gpui::core::theme::Mode;

use crate::app::{FindingList, load_theme, window_size};
use crate::strings;

#[derive(clap::Args)]
pub struct Args {
    /// 作り物の指摘の画面を PNG に書き出す。
    #[arg(long, value_name = "DIR")]
    pub capture: Option<PathBuf>,
    /// PNG の外観。省くと Paper を使う。
    #[arg(long, requires = "capture")]
    pub theme: Option<Theme>,
    /// PNG に書き出す画面。省くと一覧を使う。
    #[arg(long, requires = "capture")]
    pub page: Option<Page>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Theme {
    Paper,
    Ink,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Page {
    Inbox,
    Annotate,
    Rewriting,
    Failed,
    Confirm,
    Checks,
    Import,
    ImportDiff,
}

pub fn run(dir: PathBuf, theme: Option<Theme>, page: Option<Page>) -> Result<()> {
    fs::create_dir_all(&dir)?;
    let mode = match theme.unwrap_or(Theme::Paper) {
        Theme::Paper => Mode::Paper,
        Theme::Ink => Mode::Ink,
    };
    let page = page.unwrap_or(Page::Inbox);
    let name = match page {
        Page::Inbox => "inbox",
        Page::Annotate => "annotate",
        Page::Rewriting => "rewriting",
        Page::Failed => "failed",
        Page::Confirm => "confirm",
        Page::Checks => "checks",
        Page::Import => "import",
        Page::ImportDiff => "import-diff",
    };
    let path = dir.join(format!("{name}-{}.png", mode.name()));
    gpui_platform::application().run(move |cx: &mut App| {
        load_theme(cx, mode);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(-10000.), px(-10000.)),
                size: window_size(),
            })),
            focus: false,
            show: true,
            ..Default::default()
        };
        let handle = cx.open_window(options, move |window, cx| {
            cx.new(|cx| match page {
                Page::Inbox => FindingList::example(window, cx),
                Page::Annotate => FindingList::example_annotation(window, cx),
                Page::Rewriting => FindingList::example_rewrite(false, window, cx),
                Page::Failed => FindingList::example_rewrite(true, window, cx),
                Page::Confirm => FindingList::example_confirm(window, cx),
                Page::Checks => FindingList::example_checks(window, cx),
                Page::Import => FindingList::example_import(false, window, cx),
                Page::ImportDiff => FindingList::example_import(true, window, cx),
            })
        });
        let handle = match handle.context(strings::OPEN_WINDOW) {
            Ok(handle) => handle,
            Err(error) => capture_error(error),
        };
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            cx.update(|cx| {
                let result = cx
                    .update_window(handle.into(), |_, window, cx| -> Result<()> {
                        window.draw(cx).clear(cx);
                        window.refresh();
                        window.draw(cx).clear(cx);
                        window.render_to_image()?.save(&path)?;
                        Ok(())
                    })
                    .and_then(|result| result);
                if let Err(error) = result {
                    capture_error(error);
                }
                println!("{}", path.display());
                cx.quit();
            });
        })
        .detach();
    });
    Ok(())
}

fn capture_error(error: anyhow::Error) -> ! {
    eprintln!("jr: {error:#}");
    std::process::exit(1);
}
