use std::{cell::Cell, collections::HashMap, rc::Rc};

use gpui_kit::{
    component::{
        WindowExt,
        menu::{PopupMenu, PopupMenuItem},
    },
    *,
};

struct OpenMenu {
    view: Entity<PopupMenu>,
    position: Point<Pixels>,
    restore_focus: Option<WeakFocusHandle>,
    _dismiss: Subscription,
    _blur: Subscription,
}

struct Menus {
    open: HashMap<WindowId, OpenMenu>,
    _window_closed: Subscription,
}

impl Global for Menus {}

pub(super) fn is_trigger(event: &KeyDownEvent) -> bool {
    let key = &event.keystroke;
    !event.is_held
        && !key.modifiers.control
        && !key.modifiers.alt
        && !key.modifiers.platform
        && (key.key.eq_ignore_ascii_case("menu")
            || key.modifiers.shift && key.key.eq_ignore_ascii_case("f10"))
}

pub(super) fn list_anchor(scroll: &UniformListScrollHandle, row: usize) -> Option<Point<Pixels>> {
    let state = scroll.0.borrow();
    let height = state.last_item_size?.item.height;
    let bounds = state.base_handle.bounds();
    let offset = state.base_handle.offset();
    let y = (height * (row + 1) as f32 + offset.y)
        .max(px(0.))
        .min(bounds.size.height);
    Some(point(bounds.origin.x, bounds.origin.y + y))
}

pub(super) fn is_open(window: &Window, cx: &App) -> bool {
    let id = window.window_handle().window_id();
    cx.try_global::<Menus>()
        .is_some_and(|menus| menus.open.contains_key(&id))
}

pub(super) fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let id = window.window_handle().window_id();
    let menu = cx.try_global::<Menus>()?.open.get(&id)?;
    Some(
        deferred(
            anchored()
                .position(menu.position)
                .snap_to_window_with_margin(px(8.))
                .child(menu.view.clone()),
        )
        .with_priority(base::POPUP_PRIORITY)
        .into_any(),
    )
}

pub(super) fn show(
    window: &mut Window,
    cx: &mut App,
    position: Option<Point<Pixels>>,
    build: impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) {
    let id = window.window_handle().window_id();
    let position = position.unwrap_or_else(|| window.mouse_position());
    let previous = cx
        .try_global::<Menus>()
        .and_then(|menus| menus.open.get(&id))
        .filter(|menu| menu.view.focus_handle(cx).contains_focused(window, cx));
    let focus = previous
        .and_then(|menu| menu.restore_focus.clone())
        .or_else(|| window.focused(cx).map(|focus| focus.downgrade()));
    window.defer(cx, move |window, cx| {
        let view = PopupMenu::build(window, cx, |menu, window, cx| {
            let menu = menu
                .scrollable(true)
                .max_w(window.viewport_size().width - px(16.))
                .max_h(window.viewport_size().height - px(16.));
            build(menu, window, cx)
        });
        if view.read(cx).is_empty() {
            return;
        }
        let dismiss = window.subscribe(&view, cx, move |menu, _: &DismissEvent, window, cx| {
            let menus = &mut cx.global_mut::<Menus>().open;
            if menus
                .get(&id)
                .is_none_or(|open| open.view.entity_id() != menu.entity_id())
            {
                return;
            }
            let restore = menus.remove(&id).and_then(|open| open.restore_focus);
            if menu.focus_handle(cx).contains_focused(window, cx) {
                if let Some(handle) = restore.as_ref().and_then(WeakFocusHandle::upgrade) {
                    handle.focus(window, cx);
                } else {
                    window.focus_prev(cx);
                }
            }
            window.refresh();
        });
        let view_id = view.entity_id();
        let menu_focus = view.focus_handle(cx);
        let blur = window.on_focus_out(&menu_focus, cx, move |_, window, cx| {
            let menus = &mut cx.global_mut::<Menus>().open;
            if menus
                .get(&id)
                .is_some_and(|open| open.view.entity_id() == view_id)
            {
                menus.remove(&id);
                window.refresh();
            }
        });
        menu_focus.focus(window, cx);
        if cx.try_global::<Menus>().is_none() {
            let window_closed = cx.on_window_closed(|cx, id| {
                cx.global_mut::<Menus>().open.remove(&id);
            });
            cx.set_global(Menus {
                open: HashMap::new(),
                _window_closed: window_closed,
            });
        }
        cx.global_mut::<Menus>().open.insert(
            id,
            OpenMenu {
                view,
                position,
                restore_focus: focus,
                _dismiss: dismiss,
                _blur: blur,
            },
        );
        window.refresh();
    });
}

pub(super) fn attach<E>(
    element: E,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> E
where
    E: InteractiveElement + ParentElement,
{
    let build = Rc::new(build);
    let anchor = Rc::new(Cell::new(None));
    let measure = {
        let anchor = anchor.clone();
        canvas(
            move |bounds, _, _| anchor.set(Some(bounds.bottom_left())),
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    };
    element
        .child(measure)
        .on_mouse_down(MouseButton::Right, {
            let build = build.clone();
            move |event, window, cx| {
                cx.stop_propagation();
                show(window, cx, Some(event.position), {
                    let build = build.clone();
                    move |menu, window, cx| build(menu, window, cx)
                });
            }
        })
        .on_key_down(move |event, window, cx| {
            if is_trigger(event) {
                cx.stop_propagation();
                show(window, cx, anchor.get(), {
                    let build = build.clone();
                    move |menu, window, cx| build(menu, window, cx)
                });
            }
        })
}

pub(super) fn copy_item(label: SharedString, text: impl Into<String>) -> PopupMenuItem {
    let text = text.into();
    PopupMenuItem::new(label).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    })
}

pub(super) fn action_item(label: SharedString, enabled: bool) -> PopupMenuItem {
    PopupMenuItem::new(label).disabled(!enabled)
}

pub(super) fn target_item<T: 'static>(
    label: SharedString,
    enabled: bool,
    owner: WeakEntity<T>,
    action: impl Fn(&mut T, &mut Window, &mut Context<T>) -> bool + 'static,
) -> PopupMenuItem {
    action_item(label, enabled).on_click(move |_, window, cx| {
        let id = window.window_handle().window_id();
        if let Some(focus) = cx
            .try_global::<Menus>()
            .and_then(|menus| menus.open.get(&id))
            .and_then(|menu| menu.restore_focus.as_ref()?.upgrade())
        {
            focus.focus(window, cx);
        }
        if owner
            .update(cx, |owner, cx| action(owner, window, cx))
            .unwrap_or(false)
        {
            return;
        }
        window.open_alert_dialog(cx, |dialog, _, _| {
            let label = super::message("menu_stale");
            dialog.title(
                div()
                    .id("menu-stale-target")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(label.clone())
                    .child(label),
            )
        });
    })
}

#[cfg(test)]
mod tests;
