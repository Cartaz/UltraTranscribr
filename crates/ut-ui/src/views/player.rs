//! Audio player bar.

use iced::widget::{column, container, row, slider, text};
use iced::{Alignment, Element, Length, Padding};
use suite_ui::{ThemeTokens, neu_inset};
use ut_core::languages::format_timestamp_mmss;

use crate::state::{AppState, ChoiceItem, Message, PlayerMsg, PlayerTarget};
use crate::widgets::{COLOR_MUTED_DARK, neu_btn, neu_combo, neu_slider};

const SPEEDS: [(&str, &str); 4] = [("0.5", "0.5×"), ("1", "1×"), ("1.5", "1.5×"), ("2", "2×")];

pub fn view(state: &AppState, target: PlayerTarget) -> Element<'_, Message> {
    let player = &state.controller.player;
    let available = state.player_path(target).is_some();
    let owns = state.player_owns(target);
    let playing = owns && player.is_playing();
    let (position, duration) = if owns {
        (player.position_seconds(), player.duration_seconds())
    } else {
        (0.0, 0.0)
    };
    let send = move |message| Message::Player(target, message);

    let clock = text(format!(
        "{} / {}",
        format_timestamp_mmss(position),
        format_timestamp_mmss(duration)
    ))
    .size(12)
    .color(if available {
        ThemeTokens::TEXT
    } else {
        COLOR_MUTED_DARK
    });
    let seek = slider(
        0.0..=duration.max(1.0),
        position.min(duration.max(1.0)),
        move |seconds| send(PlayerMsg::Seek(seconds)),
    )
    .step(0.1)
    .style(neu_slider)
    .width(Length::Fill);
    let volume = slider(0.0..=1.0f32, player.volume(), move |v| {
        send(PlayerMsg::Volume(v))
    })
    .step(0.05f32)
    .style(neu_slider)
    .width(Length::Fixed(90.0));
    let speeds: Vec<ChoiceItem> = SPEEDS
        .iter()
        .map(|(value, label)| ChoiceItem::new(*value, *label))
        .collect();
    let current = speeds
        .iter()
        .find(|c| c.value.parse::<f32>() == Ok(player.speed()))
        .cloned();

    let transport = row![
        neu_btn(
            if playing { "Pausa" } else { "Play" },
            playing,
            true,
            false,
            available.then(|| send(PlayerMsg::Toggle)),
        ),
        clock,
        seek,
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let sound = row![
        neu_btn(
            if player.is_muted() { "Muto" } else { "Audio" },
            player.is_muted(),
            true,
            false,
            available.then(|| send(PlayerMsg::Mute)),
        ),
        volume,
        container(text("")).width(Length::Fill),
        container(neu_combo(speeds, current, move |c| send(PlayerMsg::Speed(
            c
        ))))
        .width(Length::Fixed(92.0)),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    neu_inset(
        column![transport, sound]
            .spacing(6)
            .padding(Padding::from([8, 12]))
            .width(Length::Fill),
    )
    .radius(20.0)
    .width(Length::Fill)
    .into()
}
