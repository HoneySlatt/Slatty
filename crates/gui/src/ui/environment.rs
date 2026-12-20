//! One launch environment editor for Settings and Game settings.

use iced::widget::{
    Column, Space, button, column, container, row, scrollable, text_input, toggler,
};
use iced::{Alignment, Element, Length, Padding};
use slatty_core::environment::{MAX_VARIABLES, Variable};

use super::{dialog_over, note};
use crate::environment::{Edit, Editor};
use crate::theme::{self, bold, text, tokens};
use crate::{App, Message};

impl App {
    pub(super) fn environment_dialog<'a>(
        &'a self,
        page: Element<'a, Message>,
        editor: &'a Editor,
    ) -> Element<'a, Message> {
        let scope = match &editor.game {
            Some(id) => self.title_of(id),
            None => "Defaults for all games started by Slatty".into(),
        };
        let ready = editor.loaded && !editor.busy;
        let room = ready && editor.rows.len() < MAX_VARIABLES;
        let mut fields = Column::new().spacing(10).padding(Padding::ZERO.right(14));
        if editor.busy {
            fields = fields.push(note(if editor.loaded {
                "Saving…"
            } else {
                "Loading…"
            }));
        } else if editor.loaded {
            if editor.game.is_some() {
                // Keep one child above the inputs so typing a matching name never moves focus.
                let mut inherited = column![note(
                    "Switch off an override to skip its default. Remove it to use the default again."
                )].spacing(10);
                for (i, default) in editor
                    .defaults
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| editor.inherits(row))
                {
                    inherited = inherited.push(
                        row![
                            text(format!("{}  ·  Default", default.name))
                                .size(14)
                                .width(Length::FillPortion(2)),
                            container(
                                text(&default.value)
                                    .size(14)
                                    .wrapping(iced::widget::text::Wrapping::None)
                            )
                            .width(Length::FillPortion(3))
                            .clip(true),
                            button(text("Override").size(14))
                                .style(theme::tonal)
                                .padding([7, 12])
                                .on_press_maybe(
                                    room.then_some(Message::Environment(Edit::Override(i)))
                                ),
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    );
                }
                fields = fields.push(inherited);
            }
            if editor.rows.is_empty() {
                fields = fields.push(note("Add a variable such as MANGOHUD with value 1."));
            } else {
                fields = fields.push(
                    row![
                        text("On").size(14).width(44),
                        text("Name").size(14).width(Length::FillPortion(2)),
                        text("Value").size(14).width(Length::FillPortion(3)),
                        Space::new().width(80),
                    ]
                    .spacing(10),
                );
                for (i, variable) in editor.rows.iter().enumerate() {
                    fields = fields.push(variable_row(i, variable));
                }
            }
        }
        let body = container(
            scrollable(fields)
                .id(crate::environment::LIST)
                .style(theme::scroller),
        )
        .max_height((self.window.height - 310.0).max(110.0));
        let actions = row![
            button(text("Add variable").size(14))
                .padding([9, 14])
                .style(theme::tonal)
                .on_press_maybe(room.then_some(Message::Environment(Edit::Add))),
            Space::new().width(Length::Fill),
            button(text("Cancel").size(14))
                .padding([9, 14])
                .style(theme::tonal)
                .on_press_maybe((!editor.busy).then_some(Message::Environment(Edit::Cancel))),
            button(text("Save").size(14))
                .padding([9, 18])
                .style(theme::primary)
                .on_press_maybe(ready.then_some(Message::Environment(Edit::Save))),
        ]
        .spacing(10);
        let content = column![
            column![text("Environment variables").size(24).font(bold()), note(scope)].spacing(4),
            body,
            note("Used from the next launch. Values are stored as plain text. Never enter passwords or tokens."),
        ].push(editor.error.as_deref().map(|e| text(e).size(14).color(tokens().danger)))
         .push(actions).spacing(18);
        dialog_over(
            page,
            container(content)
                .max_width(730)
                .padding(24)
                .style(theme::card),
            None,
            self.arrived("environment"),
        )
    }
}

fn variable_row(i: usize, variable: &Variable) -> Element<'_, Message> {
    row![
        container(
            toggler(variable.enabled)
                .size(21)
                .on_toggle(move |on| Message::Environment(Edit::Toggle(i, on)))
        )
        .width(44),
        text_input("Name", &variable.name)
            .on_input(move |s| Message::Environment(Edit::Name(i, s)))
            .font(theme::font())
            .size(15)
            .style(theme::field)
            .padding([9, 10])
            .width(Length::FillPortion(2)),
        text_input("Value", &variable.value)
            .on_input(move |s| Message::Environment(Edit::Value(i, s)))
            .font(theme::font())
            .size(15)
            .style(theme::field)
            .padding([9, 10])
            .width(Length::FillPortion(3)),
        button(text("Remove").size(14))
            .width(80)
            .padding([9, 10])
            .style(theme::tonal)
            .on_press(Message::Environment(Edit::Remove(i))),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}
