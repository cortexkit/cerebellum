//! Opening the menus that lead to a menu command, during a press that brought
//! the application forward, and closing them again.
//!
//! A menu may never stay open on the person's screen after the run. Closing one
//! is a message to the application, which may take its time to answer, while
//! the application the person was in has to come back without delay. So each
//! close runs on a thread of its own, at the same time as the restore, and the
//! run only waits for it afterwards.

use super::*;
use cerebellum_computer::app_state::menu::{menu_bar_place, MenuBarPlace, MenuShortcut};
use cerebellum_computer::dispatch::{MenuOpening, RESTORE_WAIT_MS};

/// How long one close may wait for the application's answers. It runs beside
/// the restore, so a bound no longer than the restore's own adds nothing to
/// the call for an application that doesn't answer.
const MENU_CLOSE_WAIT: Duration = Duration::from_millis(RESTORE_WAIT_MS);

/// What makes a menu item the command it was, apart from its handle. An
/// application may rebuild a menu as it opens, and an item's handle can then
/// answer for whatever took its place.
#[derive(PartialEq, Eq)]
struct ItemIdentity {
    title: Option<String>,
    shortcut: Option<MenuShortcut>,
}

impl ItemIdentity {
    /// `None` when the item can't be read, or is no longer a menu item.
    fn read(source: &dyn AppStateSource, item: &ElementHandle) -> Option<Self> {
        let facts = source.element_facts(item).ok()?;
        (facts.role.as_deref() == Some("AXMenuItem")).then(|| Self {
            title: facts.title,
            shortcut: source.menu_shortcut(item),
        })
    }
}

/// Whether the item leads to a submenu. A press on such an item opens it, and
/// never runs a command.
fn leads_to_submenu(source: &dyn AppStateSource, item: &ElementHandle) -> bool {
    source
        .first_child(item)
        .ok()
        .flatten()
        .and_then(|child| source.element_facts(&child).ok())
        .is_some_and(|facts| facts.role.as_deref() == Some("AXMenu"))
}

/// A menu command as it was before the run opened its menu, and the way to it.
struct MenuCommand {
    step: usize,
    place: MenuBarPlace,
    named: ItemIdentity,
    parents: Vec<ItemIdentity>,
    leads_to_submenu: bool,
}

/// The menu a run opened and has not yet closed.
struct OpenedMenu {
    title: ElementHandle,
    menu: Option<ElementHandle>,
    /// The step's press took effect. A command closes its menu by itself.
    command_ran: bool,
    leads_to_submenu: bool,
}

struct MenuClose {
    source: Arc<dyn AppStateSource>,
    opened: OpenedMenu,
}

impl MenuClose {
    fn run(&self) {
        #[cfg(target_os = "macos")]
        let _ax =
            cerebellum_macos::ax_budget::bound_messages_until(Instant::now() + MENU_CLOSE_WAIT);
        #[cfg(not(target_os = "macos"))]
        let _ = MENU_CLOSE_WAIT;
        let title = &self.opened.title;
        let still_open = || self.source.menu_is_open(title) == Some(true);
        if self.opened.command_ran && !self.opened.leads_to_submenu && !still_open() {
            return;
        }
        let menu = self.opened.menu.as_ref().unwrap_or(title);
        if self.source.cancel_menu(menu).is_err() || still_open() {
            // The menu's title takes the same request.
            let _ = self.source.cancel_menu(title);
        }
    }
}

/// A close under way on its own thread, or one that couldn't get a thread and
/// runs once the restore is over.
enum Closing {
    Running(std::thread::JoinHandle<()>),
    Deferred(Arc<MenuClose>),
}

/// The menus of one run: the command they lead to, the one that is open, and
/// the closes still under way.
pub(super) struct RunMenus {
    source: Arc<dyn AppStateSource>,
    command: Option<MenuCommand>,
    opened: Option<OpenedMenu>,
    closing: Vec<Closing>,
}

/// The way to the next menu to open.
pub(super) enum NextMenu {
    /// Press this element, whose role is given, to open it.
    Press(ElementHandle, &'static str),
    /// There is nothing to press, for this reason.
    Stop(MenuOpening),
    /// The element, or an item on the way to it, is no longer the one it was.
    Stale,
    /// The command is never pressed, so its menu isn't opened either.
    Blocked(ElementFacts),
}

impl RunMenus {
    pub(super) fn new(source: Arc<dyn AppStateSource>) -> Self {
        Self {
            source,
            command: None,
            opened: None,
            closing: Vec::new(),
        }
    }

    /// Find what opens menu `level` on the way to `item`.
    pub(super) fn next(&mut self, step: usize, level: usize, item: &ElementHandle) -> NextMenu {
        let source = self.source.clone();
        let source = source.as_ref();
        if !source.has_macos_menu_bar() {
            return NextMenu::Stop(MenuOpening::NothingToOpen);
        }
        if level == 0 {
            // A close still under way could close the menu about to open.
            self.finish_closing();
            self.command = None;
            let Ok(facts) = source.element_facts(item) else {
                return NextMenu::Stop(MenuOpening::NothingToOpen);
            };
            if facts.role.as_deref() != Some("AXMenuItem") {
                return NextMenu::Stop(MenuOpening::NothingToOpen);
            }
            if is_blocked_menu_item(source, &facts, item) {
                return NextMenu::Blocked(facts);
            }
            let Some(place) = menu_bar_place(source, &facts, item) else {
                return NextMenu::Stop(MenuOpening::NothingToOpen);
            };
            let named = ItemIdentity::read(source, item);
            let parents: Option<Vec<_>> = place
                .parents
                .iter()
                .map(|parent| ItemIdentity::read(source, parent))
                .collect();
            let (Some(named), Some(parents)) = (named, parents) else {
                return NextMenu::Stale;
            };
            let title = place.title.clone();
            self.command = Some(MenuCommand {
                step,
                place,
                named,
                parents,
                leads_to_submenu: leads_to_submenu(source, item),
            });
            return NextMenu::Press(title, "AXMenuBarItem");
        }
        let Some((parent, was)) = self
            .command
            .as_ref()
            .filter(|command| command.step == step)
            .and_then(|command| {
                let at = level - 1;
                Some((command.place.parents.get(at)?, command.parents.get(at)?))
            })
        else {
            return NextMenu::Stop(MenuOpening::NothingToOpen);
        };
        // Another item in its place could be a command, which a press runs.
        if ItemIdentity::read(source, parent).as_ref() != Some(was)
            || !leads_to_submenu(source, parent)
        {
            return NextMenu::Stale;
        }
        if source.element_enabled(parent) == Some(false) {
            return NextMenu::Stop(MenuOpening::NotYet);
        }
        NextMenu::Press(parent.clone(), "AXMenuItem")
    }

    /// Press what [`Self::next`] found. The menu counts as open from before the
    /// press, since an answer that fails or never comes doesn't say it isn't.
    pub(super) fn open(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        opener: &ElementHandle,
    ) -> Result<(), ElementActionError> {
        if let Some(command) = &self.command {
            self.opened.get_or_insert_with(|| OpenedMenu {
                title: command.place.title.clone(),
                menu: command.place.menu.clone(),
                command_ran: false,
                leads_to_submenu: command.leads_to_submenu,
            });
        }
        self.source.press(opener)
    }

    /// Whether `item` is still the command it was before this run opened its
    /// menu. A step whose menu this run didn't open has nothing to compare.
    pub(super) fn still_names(&self, step: usize, item: &ElementHandle) -> bool {
        self.command
            .as_ref()
            .filter(|command| command.step == step)
            .is_none_or(|command| {
                ItemIdentity::read(self.source.as_ref(), item).as_ref() == Some(&command.named)
            })
    }

    pub(super) fn command_ran(&mut self) {
        if let Some(opened) = &mut self.opened {
            opened.command_ran = true;
        }
    }

    /// Start closing the open menu, without waiting for the application.
    /// `person_acted` says the person used the input devices since the press.
    pub(super) fn close(&mut self, person_acted: bool) {
        let Some(opened) = self.opened.take() else {
            return;
        };
        if opened.command_ran && !opened.leads_to_submenu && person_acted {
            // The command closed its own menu, so one that is open now was
            // opened by the person.
            return;
        }
        let close = Arc::new(MenuClose {
            source: self.source.clone(),
            opened,
        });
        let on_thread = close.clone();
        self.closing.push(
            std::thread::Builder::new()
                .name("menu-close".into())
                .spawn(cerebellum_core::thread_entry::protect(move || {
                    on_thread.run()
                }))
                .map_or(Closing::Deferred(close), Closing::Running),
        );
    }

    /// Wait for every close under way, each at most [`MENU_CLOSE_WAIT`].
    pub(super) fn finish_closing(&mut self) {
        for closing in self.closing.drain(..) {
            match closing {
                Closing::Running(thread) => {
                    let _ = thread.join();
                }
                Closing::Deferred(close) => close.run(),
            }
        }
    }
}
