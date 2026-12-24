//! Typing into fields that have no window of their own, as in every browser and
//! Electron app: pages in our own Edge, one process for each. The pages come
//! from files, so no network is needed. What arrived is told by the page itself
//! in its title, which Windows gives us, and never by the product's reply.

use super::*;
use crate::input_rules::{WebField, WebPage, WEB_LEVELS, WEB_TEXT, WEB_TITLE};
use cerebellum_computer::platform::{windows::identity::IdentityError, ProcessGrant};

/// Edge starts slowly on a busy machine, above all with a new profile.
const PAGE_BOUND: Duration = Duration::from_secs(20);
/// How often to read which program Edge is, when that ran out of time.
const IDENTITY_ATTEMPTS: usize = 10;
const LONG_PAGE_LINES: usize = 1_500;

fn html(field: WebField) -> String {
    let (kind, levels) = match field {
        WebField::Ordinary | WebField::EndOfALongPage => ("text", 0),
        WebField::Password => ("password", 0),
        WebField::NestedPassword => ("password", WEB_LEVELS),
    };
    // Without a role and a name, Edge leaves a plain box out of what it tells
    // other programs, and the field would not be nested for them.
    let open: String = (0..levels)
        .map(|level| format!(r#"<div role="group" aria-label="level {level}">"#))
        .collect();
    let close = "</div>".repeat(levels);
    // As many elements before the field as a real page has. The field stays at
    // the top of the view, so nothing scrolls.
    let before: String = match field {
        WebField::EndOfALongPage => (0..LONG_PAGE_LINES)
            .map(|line| format!("<p>Line {line} of the page</p>"))
            .collect(),
        _ => String::new(),
    };
    // The page never tells the characters of a password field, only how many.
    format!(
        r#"<!doctype html><meta charset="utf-8"><title>{WEB_TITLE}</title>
{before}{open}<input id="field" style="position:fixed;top:8px;left:8px" type="{kind}" aria-label="CK DESK WEB FIELD" autocomplete="off" autofocus>{close}
<script>
const field = document.getElementById("field");
let changes = 0;
field.addEventListener("input", () => changes++);
const tell = () => {{
  const focused = document.hasFocus() && document.activeElement === field;
  const text = field.type === "password" ? "" : encodeURIComponent(field.value);
  document.title = `{WEB_TITLE}|focused=${{focused}}|characters=${{field.value.length}}|changes=${{changes}}|text=${{text}}|`;
}};
field.focus();
setInterval(tell, 50);
tell();
</script>"#
    )
}

/// What UI Automation says about the field with the focus: whether it has a
/// window of its own, whether it is a password field, and how many elements
/// hold it. The product decides by the same facts, so they show what a row
/// really tested.
fn witness(grant: &ProcessGrant, window: u32) -> std::result::Result<String, &'static str> {
    let generation = grant
        .process_generation_evidence
        .parse()
        .map_err(|_| "process_generation")?;
    let until = Instant::now() + Duration::from_secs(2);
    cerebellum_windows::with_scoped_uia(grant.pid, generation, until, move |uia| {
        let look = || {
            let read = |_| "uia_read";
            let field = uia.focused().map_err(read)?.ok_or("no_focused_element")?;
            let root = uia.at_window(window).map_err(read)?;
            let mut levels = 0;
            let mut holder = uia.parent(&field).map_err(read)?;
            while let Some(element) = holder {
                levels += 1;
                if uia.same(&element, &root).map_err(read)? {
                    break;
                }
                holder = uia.parent(&element).map_err(read)?;
            }
            Ok(format!(
                "native_window={:?} is_password={} levels_to_the_window={levels}",
                uia.native_window(&field).map_err(read)?,
                uia.password(&field).map_err(read)?,
            ))
        };
        Ok::<_, cerebellum_windows::AccessibilityReadFailure>(look())
    })
    .map_err(|_| "scoped_uia")?
}

fn page(window: u32) -> Option<WebPage> {
    WebPage::from_title(&window_identity_facts(window).ok()?.title)
}

async fn page_when(window: u32, ready: impl Fn(&WebPage) -> bool) -> Option<WebPage> {
    let until = Instant::now() + PAGE_BOUND;
    loop {
        let told = page(window).filter(&ready);
        if told.is_some() || Instant::now() >= until {
            return told;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn edge_grant(edge: &Process) -> Result<ProcessGrant> {
    let mut last = IdentityError::Deadline;
    for _ in 0..IDENTITY_ATTEMPTS {
        match identity::live_identity(edge.pid(), Instant::now() + identity::IDENTITY_BOUND) {
            Ok(live) => return Ok(live.grant(edge.pid())),
            Err(error) => last = error,
        }
        if !matches!(last, IdentityError::Deadline) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(format!("Edge's identity is unreadable: {}", packaged::code(&last)).into())
}

impl Desk<'_> {
    pub(super) async fn web(&mut self) -> Result<()> {
        for (id, field) in [
            ("I.type.web", WebField::Ordinary),
            ("I.type.web.long", WebField::EndOfALongPage),
            ("I.type.web.password", WebField::Password),
            ("I.type.web.password.nested", WebField::NestedPassword),
        ] {
            // A page that can't be tested fails its own row only.
            let (problems, detail) = match self.type_into_page(field).await {
                Ok(seen) => seen,
                Err(error) => (vec!["the_page_was_not_tested"], error.to_string()),
            };
            self.row(id, &problems, detail)?;
        }
        Ok(())
    }

    async fn type_into_page(&mut self, field: WebField) -> Result<(Problems, String)> {
        if !front::get_front(self.run, &mut self.child, self.window.0, self.sibling).await? {
            return Err("the fixture, which hands the front to Edge, isn't in front".into());
        }
        let folder = self.run.scratch.join(format!("web-{field:?}"));
        fs::create_dir_all(&folder)?;
        let file = folder.join("page.html");
        fs::write(&file, html(field))?;
        let program =
            PathBuf::from(env::var_os("ProgramFiles(x86)").ok_or("no machine-wide Edge path")?)
                .join("Microsoft/Edge/Application/msedge.exe");
        let mut edge = Process::spawn(
            Command::new(program)
                .arg(format!(
                    "--user-data-dir={}",
                    folder.join("profile").display()
                ))
                .args([
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-background-networking",
                    "--disable-background-mode",
                    "--force-renderer-accessibility",
                ])
                .arg(&file),
        )?;
        let window = rows::owned_windows(&mut edge, 1)
            .await?
            .first()
            .ok_or("Edge showed no window")?
            .number;
        page_when(window, |_| true)
            .await
            .ok_or("the page never told anything")?;
        let grant = edge_grant(&edge).await?;
        self.edge_in_front(&edge, window).await?;
        let before = page_when(window, |page| page.focused)
            .await
            .ok_or("the field of the page never had the focus")?;
        let witness = witness(&grant, window);
        // The product asks whether it may use this Edge. The window is the
        // check's own, so the check allows it, for this one process.
        let _permit = self.probe.route.allow_running_app(&grant)?;
        let target = grant.bundle_identity.as_str();
        // An agent reads the app first, and the product compares with that read.
        let read = self
            .call("computer.read_state", json!({"target": target}), false)
            .await?;
        let args = json!({"target": target, "text": WEB_TEXT});
        let call = self.call("computer.type", args, true).await?;
        tokio::time::sleep(QUIET).await;
        let after = page(window).ok_or("the page told nothing after the text")?;
        let problems = rules::web_problems(field, &call.seen(), &before, &after);
        let detail = format!(
            "page_before={before:?} page_after={after:?} field={witness:?} focus_in_the_read={} remedy={} {}",
            read.reply["focused_element_id"],
            call.reply["remedy"],
            call.describe()
        );
        edge.close(window)?;
        let _ = edge.wait_for(Duration::from_secs(2))?;
        Ok((problems, detail))
    }

    async fn edge_in_front(&self, edge: &Process, window: u32) -> Result<()> {
        let until = Instant::now() + FRONT_BOUND;
        while foreground_window_number() != Some(window) {
            if foreground_window_number() == Some(self.window.0) {
                hand_front_to((&self.child, self.window.0), (edge, window))?;
            }
            if Instant::now() >= until {
                return Err(format!(
                    "wanted Edge's hwnd={window} in front; {}",
                    Foreground::observe().describe()
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }
}
