//! The groups in the editor of the access rules.

use gpui::{div, prelude::*, AnyElement, Context, SharedString, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::Input;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Sizable};

use crate::net::{Group, Subject};
use crate::ui::access_rules::{heading, list_button, note, side_list, RulesEditor};
use crate::ui::colors;

/// The official client writes the names of new groups in small letters, and the server tells them apart.
fn check_name(name: &str, groups: &[Group]) -> Result<String, &'static str> {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return Err("Write the name of the group.");
    }
    if Subject::parse(&name) != Subject::Group(name.clone()) {
        return Err("This name has a meaning of its own on the server.");
    }
    if groups.iter().any(|group| group.name == name) {
        return Err("There is already a group with this name.");
    }
    Ok(name)
}

impl RulesEditor {
    fn group(&self) -> Option<&Group> {
        self.groups.iter().find(|group| Some(&group.name) == self.selected_group.as_ref())
    }

    fn change_group(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Group)) {
        if let Some(group) = self.groups.iter_mut().find(|group| Some(&group.name) == self.selected_group.as_ref()) {
            change(group);
        }
        self.changed(cx);
    }

    pub(super) fn clear_group_problem(&mut self, cx: &mut Context<Self>) {
        self.group_problem = None;
        self.wanted_member = None;
        cx.notify();
    }

    pub(super) fn add_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match check_name(&self.new_group.read(cx).value(), &self.groups) {
            Ok(name) => {
                self.selected_group = Some(name.clone());
                self.groups.push(Group::new(name));
                self.groups.sort_by(|one, other| one.name.cmp(&other.name));
                self.new_group.update(cx, |field, cx| field.set_value("", window, cx));
                self.changed(cx);
            }
            Err(problem) => {
                self.group_problem = Some(problem.into());
                cx.notify();
            }
        }
    }

    /// Removes the group. One that comes from above stays, without what this channel changed about it.
    fn remove_group(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.groups.iter().position(|group| Some(&group.name) == self.selected_group.as_ref()) else { return };
        if self.groups[index].inherited {
            let group = &mut self.groups[index];
            *group = Group { inherited: true, from_above: std::mem::take(&mut group.from_above), ..Group::new(std::mem::take(&mut group.name)) };
        } else {
            self.groups.remove(index);
            self.selected_group = self.groups.get(index).or(self.groups.last()).map(|group| group.name.clone());
        }
        self.changed(cx);
    }

    pub(super) fn add_member(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_member.read(cx).value();
        let Some(group) = self.selected_group.clone().filter(|_| !name.trim().is_empty()) else { return };
        self.group_problem = None;
        self.wanted_member = Some((group, name.clone()));
        if self.user_called(&name).is_some() {
            self.member_named(window, cx);
        } else {
            self.find_user(&name);
        }
        cx.notify();
    }

    /// Lets the wanted member join, now that the server has given names.
    pub(super) fn member_named(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((group, name)) = self.wanted_member.take() else { return };
        let Some(id) = self.user_called(&name) else {
            self.group_problem = Some("There is no registered user with this name.".into());
            return;
        };
        if let Some(group) = self.groups.iter_mut().find(|known| known.name == group) {
            group.excluded.remove(&id);
            if !(group.inherits && group.from_above.contains(&id)) {
                group.added.insert(id);
            }
        }
        self.new_member.update(cx, |field, cx| field.set_value("", window, cx));
        self.changed(cx);
    }

    pub(super) fn groups_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let list: Vec<_> = self
            .groups
            .iter()
            .map(|group| {
                let name = group.name.clone();
                let selected = self.selected_group.as_ref() == Some(&name);
                let title = SharedString::from(name.clone());
                list_button(SharedString::from(format!("group-{name}")), "icons/rumble/users.svg", title, selected, group.inherited, cx).on_click(cx.listener(
                    move |editor, _, _, cx| {
                        editor.selected_group = Some(name.clone());
                        editor.clear_group_problem(cx);
                    },
                ))
            })
            .collect();
        let adding = h_flex().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.new_group).aria_label("New group"))).child(
            Button::new("add-group").icon(IconName::Plus).tooltip("Add the group").on_click(cx.listener(|editor, _, window, cx| editor.add_group(window, cx))),
        );
        let side = side_list()
            .child(v_flex().id("groups").flex_1().min_h_0().overflow_y_scroll().gap_0p5().when(list.is_empty(), |el| el.child(note("No groups", cx))).children(list))
            .child(adding);
        let problem = self.group_problem.clone().map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem));
        h_flex().size_full().gap_4().items_stretch().child(side).child(v_flex().flex_1().min_w_0().h_full().gap_3().children(problem).children(self.group_fields(cx)))
    }

    fn group_fields(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let group = self.group()?;
        let inherits = (!self.is_root()).then(|| {
            Checkbox::new("inherit-members").label("Take the members from the channels above").checked(group.inherits).on_click(cx.listener(
                |editor, checked: &bool, _, cx| editor.change_group(cx, |group| group.inherits = *checked),
            ))
        });
        let inheritable = Checkbox::new("inheritable").label("The sub-channels have this group too").checked(group.inheritable).on_click(cx.listener(
            |editor, checked: &bool, _, cx| editor.change_group(cx, |group| group.inheritable = *checked),
        ));
        let from_above = group.from_above.iter().filter(|id| group.inherits && !group.excluded.contains(id) && !group.added.contains(id));
        let mut rows: Vec<AnyElement> = vec![heading("Members", cx).into_any_element()];
        rows.extend(group.added.iter().map(|id| {
            let id = *id;
            self.member(id, None, "Remove", cx, move |group| {
                group.added.remove(&id);
            })
        }));
        rows.extend(from_above.map(|id| {
            let id = *id;
            self.member(id, Some("From the channels above"), "Exclude", cx, move |group| {
                group.excluded.insert(id);
            })
        }));
        if rows.len() == 1 {
            rows.push(note("No members", cx).into_any_element());
        }
        if !group.excluded.is_empty() {
            rows.push(heading("Excluded in this channel", cx).into_any_element());
            rows.extend(group.excluded.iter().map(|id| {
                let id = *id;
                self.member(id, None, "Stop excluding", cx, move |group| {
                    group.excluded.remove(&id);
                })
            }));
        }
        let unchanged = Group { inherited: group.inherited, from_above: group.from_above.clone(), ..Group::new(group.name.clone()) };
        let remove = if group.inherited { "Undo the changes in this channel" } else { "Remove the group" };
        let adding = h_flex().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.new_member).aria_label("Registered user"))).child(
            Button::new("add-member").label("Add").loading(self.wanted_member.is_some()).on_click(cx.listener(|editor, _, window, cx| editor.add_member(window, cx))),
        );
        let content = v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(v_flex().gap_2().children(inherits).child(inheritable))
            .child(v_flex().id(SharedString::from(format!("members-{}", group.name))).flex_1().min_h_0().overflow_y_scroll().gap_1().pr_3().children(rows))
            .child(adding)
            .child(
                h_flex().child(
                    Button::new("remove-group")
                        .small()
                        .label(remove)
                        .disabled(group.inherited && *group == unchanged)
                        .on_click(cx.listener(|editor, _, _, cx| editor.remove_group(cx))),
                ),
            );
        Some(content.into_any_element())
    }

    fn member(
        &self,
        id: u32,
        origin: Option<&'static str>,
        action: &'static str,
        cx: &mut Context<Self>,
        change: impl Fn(&mut Group) + 'static,
    ) -> AnyElement {
        h_flex()
            .gap_2()
            .child(Icon::empty().path("icons/rumble/user.svg").small())
            .child(div().min_w_0().truncate().text_sm().child(self.user_name(id)))
            .children(origin.map(|origin| note(origin, cx)))
            .child(div().flex_1())
            .child(
                Button::new((action, id as usize))
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip(action)
                    .on_click(cx.listener(move |editor, _, _, cx| editor.change_group(cx, &change))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_needs_a_name_of_its_own() {
        let groups = [Group::new("friends".into())];
        assert_eq!(check_name(" Staff ", &groups), Ok("staff".to_string()));
        for name in ["", " ", "all", "Auth", "sub,1", "~in", "#word", "$ab", "!friends", "FRIENDS"] {
            assert!(check_name(name, &groups).is_err(), "{name:?}");
        }
    }
}
