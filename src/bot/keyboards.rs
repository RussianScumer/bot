use crate::callback::Action;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};

pub fn button(text: impl Into<String>, action: Action) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(text, action.to_string())
}

/// Кнопки по `per_row` в ряд, под ними «назад» (если есть куда) и «выйти».
pub fn menu(
    buttons: Vec<InlineKeyboardButton>,
    per_row: usize,
    back: Option<Action>,
) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<_>> = buttons.chunks(per_row.max(1)).map(<[_]>::to_vec).collect();
    let mut nav = Vec::new();
    if let Some(back) = back {
        nav.push(button("« Назад", back));
    }
    nav.push(button("Выйти", Action::Abort));
    rows.push(nav);
    InlineKeyboardMarkup::new(rows)
}

/// Без кнопок: при редактировании убирает старую клавиатуру.
pub fn none() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::default()
}
