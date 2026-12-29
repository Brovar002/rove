use super::{
    Choice, Command, CommandContext, Hit, Location, Options, Scope, Shortcuts, common, panels,
    target_scope,
};
use crate::shortcuts::Shortcut;
use Location::*;
use gpui::Keystroke;

fn menu(here: Location, there: Location) -> Options {
    Options {
        scope: Scope::Item,
        context: CommandContext::panes(here, there),
        directory: false,
        archive: false,
        symlink: false,
        size: 12,
        hidden: false,
        peek: false,
        can_mark: false,
        parent: Some(panels::PARENT_FOLDER.get()),
    }
}

fn has(menu: Options, action: impl Into<Choice>) -> bool {
    let choice = action.into();
    menu.rows().iter().any(|r| r.choice == choice)
}

#[test]
fn right_click_and_keyboard_agree_on_marks_but_not_on_the_next_unmarked_row() {
    // Space advances the cursor after marking. Shift+F10 must still
    // operate on the marks while a pointer names the targeted row.
    assert_eq!(target_scope(Hit::Keyboard, true, false, 1), Scope::Marked);
    assert_eq!(target_scope(Hit::Keyboard, true, false, 3), Scope::Marked);
    assert_eq!(target_scope(Hit::Row(2), true, false, 3), Scope::Item);
    assert_eq!(target_scope(Hit::Row(2), true, true, 3), Scope::Marked);
    assert_eq!(target_scope(Hit::Row(2), true, true, 1), Scope::Item);
    assert_eq!(target_scope(Hit::Parent, false, false, 2), Scope::Parent);
    assert_eq!(
        target_scope(Hit::Background, true, true, 2),
        Scope::Directory
    );
    assert_eq!(
        target_scope(Hit::Keyboard, false, false, 0),
        Scope::Directory
    );
}

#[test]
fn no_destructive_item_actions_on_blank_space_parent_or_read_only_rows() {
    for origin in [Local, Remote, Archive] {
        for scope in [Scope::Directory, Scope::Parent] {
            let menu = Options {
                scope,
                ..menu(origin, Local)
            };
            assert_eq!(has(menu, Command::Parent), scope == Scope::Parent);
            assert_eq!(has(menu, Command::Paste), origin == Local);
            assert_eq!(has(menu, Command::CreateDirectory), origin != Archive);
            for action in [
                Command::Trash,
                Command::Move,
                Command::Rename,
                Command::Permissions,
                Command::CutSelection,
                Command::Edit,
            ] {
                assert!(!has(menu, action));
            }
        }
    }
    let archive = menu(Archive, Local);
    assert_eq!(archive.rows()[0].label, crate::tr::shortcuts::VIEW.get());
    assert_eq!(
        archive.rows().iter().map(|r| r.choice).collect::<Vec<_>>(),
        [
            Choice::Run(Command::Preview),
            Choice::Run(Command::SideView),
            Choice::Run(Command::Copy),
            Choice::Run(Command::CopyPath)
        ]
    );
    assert!(!has(menu(Local, Archive), Command::Copy));
    assert!(!has(menu(Remote, Archive), Command::Copy));
    assert!(!has(menu(Remote, Remote), Command::Move));
}

#[test]
fn transfer_direction_and_hotkeys_follow_the_active_pane_and_mapping() {
    for (src, dst, text) in [
        (Local, Local, panels::COPY_TO_PANE.get()),
        (Local, Remote, crate::tr::shortcuts::UPLOAD.get()),
        (Remote, Local, crate::tr::shortcuts::DOWNLOAD.get()),
        (Archive, Local, common::EXTRACT.get()),
    ] {
        let menu = menu(src, dst);
        let rows = menu.rows();
        let copy = rows
            .iter()
            .find(|r| r.choice == Choice::Run(Command::Copy))
            .unwrap();
        assert_eq!(copy.label, text);
        assert_eq!(has(menu, Command::Move), src == Local && dst == Local);
        let mut keys = Shortcuts::default();
        let f5 = Keystroke::parse("f5").unwrap();
        assert!(copy.matches(&f5, &keys));
        keys.set(3, Shortcut::Git);
        assert!(!copy.matches(&f5, &keys));
        assert_eq!(copy.key(&keys), "");
        keys.set(0, Shortcut::Copy);
        assert_eq!(copy.key(&keys), "F2");
        assert!(copy.matches(&Keystroke::parse("f2").unwrap(), &keys));
    }
}

#[test]
fn single_group_and_remote_capabilities_are_kept_separate() {
    let mut local = menu(Local, Local);
    local.directory = true;
    assert!(has(local, Choice::OpenOther) && has(local, Choice::OpenTab));
    assert!(!has(local, Command::Edit));
    local.scope = Scope::Marked;
    assert!(has(local, Command::BulkRename));
    assert!(has(local, Command::Organize));
    assert!(!has(local, Choice::OpenOther) && !has(local, Command::Open));
    assert!(!has(local, Command::CopyPath));
    let mut remote = menu(Remote, Local);
    assert!(has(remote, Command::Trash) && has(remote, Command::Edit));
    assert!(has(remote, Command::Preview));
    remote.size = crate::sftp::MAX_PREVIEW_BYTES + 1;
    assert!(!has(remote, Command::Preview));
    remote.directory = true;
    remote.symlink = true;
    assert!(!has(remote, Command::Open));
    assert!(!has(remote, Command::Permissions));
    assert!(!has(menu(Local, Remote), Command::Permissions));
    remote.symlink = false;
    assert!(has(remote, Command::Permissions));
    remote.scope = Scope::Marked;
    assert!(!has(remote, Command::Organize));
    assert!(!has(remote, Command::Permissions));
    assert!(menu(Remote, Local).rows().iter().any(|row| row.choice
        == Choice::Run(Command::Permissions)
        && row.matches(
            &Keystroke::parse("secondary-i").unwrap(),
            &Shortcuts::default()
        )));
}

#[test]
fn menu_follows_the_transfer_and_busy_context_of_the_function_bar() {
    for source in [Local, Remote, Archive] {
        for target in [Local, Remote, Archive] {
            let mut item = menu(source, target);
            for ready in [true, false] {
                item.context.target_ready = ready;
                for action in [Shortcut::Copy, Shortcut::Move] {
                    assert_eq!(
                        has(item, action.command().unwrap()),
                        action.context_label(item.context).is_some()
                    );
                }
            }
        }
    }
    let mut group = menu(Local, Local);
    group.scope = Scope::Marked;
    group.context.writing = true;
    assert!(!has(group, Command::BulkRename));
    assert!(!has(group, Command::Organize));
    assert!(has(group, Command::Copy));
    let mut folder = menu(Remote, Local);
    folder.scope = Scope::Directory;
    let terminal = folder
        .rows()
        .into_iter()
        .find(|r| r.choice == Choice::Run(Command::Terminal))
        .unwrap();
    assert_eq!(terminal.label, crate::tr::ssh::COMMAND.get());
    assert!(terminal.matches(&Keystroke::parse("ctrl-`").unwrap(), &Shortcuts::default()));
}
