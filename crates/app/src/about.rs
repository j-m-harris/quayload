//! What this build is, and where to find the project.

use crate::main_view::TITLE;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, WindowExt as _};
use gpui_kit::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HOME: &str = "https://j-m-harris.github.io/quayload/";
const SOURCE: &str = "https://github.com/j-m-harris/quayload";

/// The commit and its date, unless this was built outside a git repository.
fn build() -> Option<(&'static str, &'static str)> {
    option_env!("QUAYLOAD_COMMIT")?.split_once(' ')
}

fn system() -> String {
    let system = match std::env::consts::OS {
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    format!("{system}, {}", std::env::consts::ARCH)
}

/// The form for reporting a problem, with the version filled in.
fn report() -> String {
    let commit = build().map_or(String::new(), |(commit, _)| format!("%20({commit})"));
    format!("{SOURCE}/issues/new?template=problem.yml&version={VERSION}{commit}")
}

pub fn open(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, cx| {
        let quiet = cx.theme().muted_foreground;
        let row = |name: &'static str| {
            let name = div().w(px(130.)).flex_none().text_color(quiet).child(name);
            div().h_flex().child(name)
        };
        let fact =
            |id: &'static str, name, value: String| row(name).child(Label::new(value).id(id));
        let link = |id: &'static str, name, url: String| {
            let shown = url.split('?').next().unwrap_or(&url);
            let shown = shown.trim_start_matches("https://").trim_end_matches('/');
            let button = Button::new(id).link().compact().label(shown.to_owned());
            row(name).child(button.on_click(move |_, _, cx| cx.open_url(&url)))
        };
        let build = build().map(|(commit, date)| format!("{commit}, {date}"));
        dialog.title(format!("About {TITLE}")).centered().child(
            div()
                .v_flex()
                .gap_2()
                .text_sm()
                .child(fact("about-version", "Version", VERSION.into()))
                .children(build.map(|build| fact("about-build", "Built from", build)))
                .child(fact("about-system", "System", system()))
                .child(fact("about-licence", "Licence", "GPL-3.0-or-later".into()))
                .child(link("about-home", "Home page", HOME.into()))
                .child(link("about-source", "Source code", SOURCE.into()))
                .child(link("about-report", "Report a problem", report())),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::{VERSION, build, report};

    #[test]
    fn the_report_names_this_build() {
        let report = report();
        assert!(report.contains(&format!("&version={VERSION}")), "{report}");
        assert!(!report.contains(' '), "{report}");
        // The tests run in a git repository.
        let (commit, date) = build().unwrap();
        assert!(report.ends_with(&format!("%20({commit})")), "{report}");
        assert!(commit.len() >= 7 && commit.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(date.len(), "2026-12-31".len());
    }
}
