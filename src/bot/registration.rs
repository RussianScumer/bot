//! Регистрация кабинета из чата: приветствие с кнопкой «Стать репетитором»,
//! имя, часовой пояс и подтверждение.
//!
//! Состояние диалога лежит в глобальной `signup_drafts` со сроком, а не в памяти
//! бота: мастер переживает перезапуск, а кнопка старого сообщения не создаёт
//! кабинет после того, как черновик истёк или шаг сменился. Создаёт кабинет
//! только общий провижинер `crate::registration::register_tutor`.

use super::commands::{welcome, with_webapp};
use super::context::AppContext;
use super::flow::{self, Screen};
use super::keyboards::{button, none};
use super::role::Role;
use crate::callback::{Action, SignupStep};
use crate::config::Config;
use crate::models::{SignupDraft, SignupRefusal, SignupStage, TutorStatus, User};
use crate::registration::{
    register_tutor_from_draft as provision_draft, workspace_name, workspace_zone,
};
use crate::schedule::week_start;
use anyhow::Result;
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use teloxide::{
    prelude::*,
    types::{CallbackQuery, ChatId, InlineKeyboardMarkup, Message},
};

/// Сколько живёт черновик; каждый принятый шаг сдвигает срок.
pub const TTL_MINUTES: i64 = 15;

/// Регистрация закрыта: так отвечает мастер, если флаг выключили между экранами.
const CLOSED: &str = "Создание кабинета сейчас закрыто";
/// Черновика нет, он истёк или кнопка из прошлого шага.
const STALE: &str = "Черновик регистрации устарел. Начните заново: /start";
const CANCELLED: &str = "Регистрация отменена. Начать заново: /start";
const NAME_ERROR: &str = "Имя — от 1 до 80 символов.";
const FAILED: &str = "Что-то пошло не так, попробуйте ещё раз";
const CANCEL_WORD: &str = "отмена";
const WELCOME: &str =
    "Здравствуйте! Здесь можно создать профиль репетитора и перейти к расписанию.";

/// Города из макета: подпись кнопки и часовой пояс.
pub const ZONES: [(&str, &str); 5] = [
    ("Москва", "Europe/Moscow"),
    ("Калининград", "Europe/Kaliningrad"),
    ("Екатеринбург", "Asia/Yekaterinburg"),
    ("Новосибирск", "Asia/Novosibirsk"),
    ("Владивосток", "Asia/Vladivostok"),
];

/// Текущее время без долей секунды: так же его хранит база.
fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(0)
}

/// Срок черновика после принятого шага.
fn expiry(now: DateTime<Utc>) -> DateTime<Utc> {
    now + TimeDelta::minutes(TTL_MINUTES)
}

/// Понедельник недели по часам кабинета: у репетитора свой пояс, а не стартовый.
fn tutor_week(config: &Config, at: DateTime<Utc>) -> chrono::NaiveDate {
    week_start(at.with_timezone(&config.behavior().timezone).date_naive())
}

/// Подпись часового пояса как в макете: «Москва · Europe/Moscow».
fn zone_title(zone: &str) -> String {
    match ZONES.iter().find(|(_, value)| *value == zone) {
        Some((label, _)) => format!("{label} · {zone}"),
        None => zone.to_string(),
    }
}

/// Приветствие постороннего с кнопкой регистрации и, если включено, приложением.
pub fn signup_welcome(config: &Config) -> Screen {
    let screen = Screen::new(
        WELCOME,
        InlineKeyboardMarkup::new([[button(
            "Стать репетитором",
            Action::Signup {
                step: SignupStep::Start,
            },
        )]]),
    );
    with_webapp(screen, config.webapp_url.as_ref())
}

/// Шаг имени: предложенное из профиля имя можно оставить или заменить сообщением.
fn name_screen(name: Option<&str>) -> Screen {
    match name {
        Some(name) => Screen::new(
            format!(
                "Имя для учеников: {name}.\n\
                 Оставьте его кнопкой ниже или пришлите другое имя одним сообщением."
            ),
            InlineKeyboardMarkup::new([[
                button(
                    "Оставить",
                    Action::Signup {
                        step: SignupStep::KeepName,
                    },
                ),
                button(
                    "Отмена",
                    Action::Signup {
                        step: SignupStep::Cancel,
                    },
                ),
            ]]),
        ),
        None => Screen::new(
            "Как вас зовут? Пришлите имя и фамилию — их увидят ученики.",
            InlineKeyboardMarkup::new([[button(
                "Отмена",
                Action::Signup {
                    step: SignupStep::Cancel,
                },
            )]]),
        ),
    }
}

/// Шаг часового пояса: текущий по умолчанию, пять городов и ручной ввод.
fn zone_screen(ctx: &AppContext, name: &str) -> Screen {
    let default = ctx.base.behavior().timezone.name().to_string();
    let mut rows: Vec<Vec<_>> = ZONES
        .iter()
        .enumerate()
        .map(|(index, (label, _))| {
            button(
                *label,
                Action::Signup {
                    step: SignupStep::Zone(index as u8),
                },
            )
        })
        .collect::<Vec<_>>()
        .chunks(2)
        .map(<[_]>::to_vec)
        .collect();
    rows.push(vec![button(
        "Оставить",
        Action::Signup {
            step: SignupStep::KeepZone,
        },
    )]);
    rows.push(vec![button(
        "Отмена",
        Action::Signup {
            step: SignupStep::Cancel,
        },
    )]);
    Screen::new(
        format!(
            "Имя для учеников: {name}.\n\
             Часовой пояс: {}.\n\
             Оставьте его, выберите город или пришлите название пояса, например \
             Europe/Moscow. Время занятий будет показано в этом часовом поясе.",
            zone_title(&default)
        ),
        InlineKeyboardMarkup::new(rows),
    )
}

/// Подтверждение: что будет создано и одна роль у аккаунта.
fn confirm_screen(name: &str, zone: &str) -> Screen {
    Screen::new(
        format!(
            "Создать кабинет «{name}»?\n\
             Часовой пояс: {}.\n\
             У аккаунта будет одна роль — репетитор.",
            zone_title(zone)
        ),
        InlineKeyboardMarkup::new([
            vec![button(
                "Создать кабинет",
                Action::Signup {
                    step: SignupStep::Confirm,
                },
            )],
            vec![button(
                "Отмена",
                Action::Signup {
                    step: SignupStep::Cancel,
                },
            )],
        ]),
    )
}

/// Готовый кабинет: приветствие репетитора и приложение, если оно включено.
/// Имя и неделя берутся из сохранённого кабинета: Mini App мог создать его
/// раньше с другим названием, а пояс у репетитора свой.
async fn success_screen(ctx: &AppContext, user_id: i64, created: bool) -> Result<Screen> {
    let Some(tutor) = ctx.db.tutor_row(user_id).await? else {
        return Ok(Screen::new(STALE, none()));
    };
    let config = ctx.configs.get(&ctx.db.scoped(user_id)).await?;
    let welcome = welcome(&Role::Tutor, tutor_week(&config, Utc::now()));
    let head = if created {
        format!("Кабинет «{}» создан.", tutor.name)
    } else {
        format!("Кабинет «{}» уже создан.", tutor.name)
    };
    let screen = Screen::new(format!("{head}\n{}", welcome.text), welcome.keyboard);
    Ok(with_webapp(screen, ctx.base.webapp_url.as_ref()))
}

/// Экран текущего шага живого черновика; без нужного поля — просроченный.
fn current_screen(ctx: &AppContext, draft: &SignupDraft) -> Screen {
    match draft.stage {
        SignupStage::Name => name_screen(draft.name.as_deref()),
        SignupStage::Timezone => match draft.name.as_deref() {
            Some(name) => zone_screen(ctx, name),
            None => Screen::new(STALE, none()),
        },
        SignupStage::Confirm => match (draft.name.as_deref(), draft.timezone.as_deref()) {
            (Some(name), Some(zone)) => confirm_screen(name, zone),
            _ => Screen::new(STALE, none()),
        },
    }
}

/// Ответ на кнопку без живого черновика: готовый кабинет или «начните заново».
async fn stale(ctx: &AppContext, user_id: i64) -> Result<Screen> {
    Ok(match ctx.db.tutor_row(user_id).await? {
        Some(tutor) if matches!(tutor.status, TutorStatus::Active) => {
            success_screen(ctx, user_id, false).await?
        }
        _ => Screen::new(STALE, none()),
    })
}

/// Живой черновик, чьему сообщению принадлежит нажатая кнопка. `None` — черновика
/// нет, он истёк, шаг сменился или кнопка из другого сообщения: старое нажатие
/// не двигает новый черновик.
async fn live_draft(
    ctx: &AppContext,
    user_id: i64,
    prompt_message_id: Option<i64>,
) -> Result<Option<SignupDraft>> {
    let draft = ctx.db.signup_draft(user_id, now()).await?;
    Ok(draft.filter(|draft| draft.prompt_message_id == prompt_message_id))
}

/// Подсказка из профиля не проходит проверку имени: просим своё, «Отмена» остаётся.
fn invalid_name_screen() -> Screen {
    Screen::new(
        format!("{NAME_ERROR}\nПришлите другое имя одним сообщением."),
        name_screen(None).keyboard,
    )
}

/// «Стать репетитором»: проверяет право и начинает черновик с именем из профиля.
async fn start(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    prompt_message_id: Option<i64>,
) -> Result<Screen> {
    match ctx.db.tutor_row(user_id).await? {
        Some(tutor) => {
            return match tutor.status {
                TutorStatus::Active => success_screen(ctx, user_id, false).await,
                TutorStatus::Suspended => Ok(Screen::new(SignupRefusal::Suspended.text(), none())),
            };
        }
        None => {}
    }
    if !ctx.db.can_register(user_id).await? {
        return Ok(Screen::new(SignupRefusal::ExistingRole.text(), none()));
    }
    let telegram_name = telegram_name.trim();
    let name = (!telegram_name.is_empty()).then_some(telegram_name);
    let now = now();
    if !ctx
        .db
        .start_signup_draft(user_id, name, prompt_message_id, expiry(now))
        .await?
    {
        return Ok(Screen::new("Начните заново: /start", none()));
    }
    Ok(name_screen(name))
}

/// «Оставить» на шаге имени: берёт имя из профиля и переходит к часовому поясу.
/// Слишком длинную подсказку не протаскиваем дальше: просим прислать своё имя.
async fn keep_name(
    ctx: &AppContext,
    user_id: i64,
    prompt_message_id: Option<i64>,
) -> Result<Screen> {
    let now = now();
    let draft = match live_draft(ctx, user_id, prompt_message_id).await? {
        Some(draft) => draft,
        None => return stale(ctx, user_id).await,
    };
    if draft.stage != SignupStage::Name {
        return Ok(current_screen(ctx, &draft));
    }
    let Some(raw) = draft.name.as_deref() else {
        return Ok(name_screen(None));
    };
    let name = match workspace_name(raw) {
        Ok(name) => name,
        Err(_) => return Ok(invalid_name_screen()),
    };
    if !ctx
        .db
        .set_signup_name(user_id, &name, now, expiry(now))
        .await?
    {
        return stale(ctx, user_id).await;
    }
    Ok(zone_screen(ctx, &name))
}

/// Город из кнопки (`index`) или «Оставить» (`None`): переходит к подтверждению.
async fn choose_zone(
    ctx: &AppContext,
    user_id: i64,
    index: Option<u8>,
    prompt_message_id: Option<i64>,
) -> Result<Screen> {
    let now = now();
    let draft = match live_draft(ctx, user_id, prompt_message_id).await? {
        Some(draft) => draft,
        None => return stale(ctx, user_id).await,
    };
    if draft.stage != SignupStage::Timezone {
        return Ok(current_screen(ctx, &draft));
    }
    let Some(name) = draft.name.as_deref() else {
        return Ok(Screen::new(STALE, none()));
    };
    let zone = match index {
        Some(index) => match ZONES.get(index as usize) {
            Some((_, zone)) => zone.to_string(),
            None => return stale(ctx, user_id).await,
        },
        None => ctx.base.behavior().timezone.name().to_string(),
    };
    if !ctx
        .db
        .set_signup_timezone(user_id, &zone, now, expiry(now))
        .await?
    {
        return stale(ctx, user_id).await;
    }
    Ok(confirm_screen(name, &zone))
}

/// «Создать кабинет»: общий провижинер; отказ удаляет черновик, повтор идемпотентен.
/// Живость черновика проверяется ещё раз под блокировкой самой транзакции.
async fn confirm(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    prompt_message_id: Option<i64>,
) -> Result<Screen> {
    let draft = match live_draft(ctx, user_id, prompt_message_id).await? {
        Some(draft) => draft,
        None => return stale(ctx, user_id).await,
    };
    if draft.stage != SignupStage::Confirm {
        return Ok(current_screen(ctx, &draft));
    }
    let (Some(name), Some(zone)) = (draft.name.as_deref(), draft.timezone.as_deref()) else {
        return Ok(Screen::new(STALE, none()));
    };
    let seed = ctx.base.behavior().to_row();
    match provision_draft(
        &ctx.db,
        user_id,
        telegram_name,
        name,
        zone,
        &seed,
        prompt_message_id,
    )
    .await?
    {
        Some(Ok(workspace)) => success_screen(ctx, user_id, workspace.created).await,
        Some(Err(refusal)) => {
            ctx.db.end_signup_draft(user_id).await?;
            Ok(Screen::new(refusal.text(), none()))
        }
        // Отмена или новое начало получили блокировку первыми: не трогаем
        // уже новый черновик и не создаём кабинет.
        None => stale(ctx, user_id).await,
    }
}

/// Один шаг мастера. `callback_data` даёт только шаг и индекс города, а
/// `prompt_message_id` — сообщение нажатой кнопки: состояние читается из
/// черновика, поэтому подделанное или старое нажатие не создаёт кабинет и не
/// отменяет новый черновик.
async fn handle(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    step: SignupStep,
    prompt_message_id: Option<i64>,
) -> Result<Screen> {
    if !ctx.registration_open {
        return Ok(Screen::new(CLOSED, none()));
    }
    match step {
        SignupStep::Start => start(ctx, user_id, telegram_name, prompt_message_id).await,
        SignupStep::KeepName => keep_name(ctx, user_id, prompt_message_id).await,
        SignupStep::Zone(index) => choose_zone(ctx, user_id, Some(index), prompt_message_id).await,
        SignupStep::KeepZone => choose_zone(ctx, user_id, None, prompt_message_id).await,
        SignupStep::Confirm => confirm(ctx, user_id, telegram_name, prompt_message_id).await,
        SignupStep::Cancel => match live_draft(ctx, user_id, prompt_message_id).await? {
            Some(_) => {
                ctx.db.end_signup_draft(user_id).await?;
                Ok(Screen::new(CANCELLED, none()))
            }
            None => stale(ctx, user_id).await,
        },
    }
}

/// Нажатие кнопки мастера: ответ, экран шага и замена нажатого сообщения.
pub async fn on_callback(
    bot: &Bot,
    q: &CallbackQuery,
    ctx: &AppContext,
    step: SignupStep,
) -> ResponseResult<()> {
    let user_id = q.from.id.0 as i64;
    let user = User {
        id: user_id,
        username: q.from.username.clone(),
        name: q.from.full_name(),
    };
    if let Err(err) = ctx.db.upsert_user(&user).await {
        log::warn!("Не удалось сохранить пользователя {}: {err:#}", user.id);
    }
    flow::answer(bot, q, None).await;
    // Живые кнопки принадлежат только сообщению в личке отправителя; нажатие в
    // чужом чате не получает привязку и не двигает черновик.
    let prompt_message_id = q
        .message
        .as_ref()
        .filter(|message| message.chat().id == ChatId(user_id))
        .map(|message| message.id().0 as i64);
    let screen = handle(ctx, user_id, &q.from.full_name(), step, prompt_message_id)
        .await
        .unwrap_or_else(|err| {
            log::error!("Не удалось обработать шаг регистрации {user_id}: {err:#}");
            Screen::new(FAILED, none())
        });
    // Экран шага заменяет нажатое сообщение и уносит старые кнопки; группа
    // получает ответ только в личку отправителя.
    match &q.message {
        Some(message) if message.chat().id == ChatId(user_id) => {
            flow::edit(bot, message.chat().id, message.id(), screen).await
        }
        _ => {
            let has_buttons = !screen.keyboard.inline_keyboard.is_empty();
            let sent = bot
                .send_message(ChatId(user_id), screen.text)
                .reply_markup(screen.keyboard)
                .await?;
            // Экран без кнопок не становится новым шагом: живой остаётся прежний.
            if has_buttons {
                if let Err(err) = ctx
                    .db
                    .set_signup_prompt(user_id, sent.id.0 as i64, now())
                    .await
                {
                    log::warn!(
                        "Не удалось привязать шаг регистрации {user_id} к сообщению: {err:#}"
                    );
                }
            }
            Ok(())
        }
    }
}

/// Текстовый ответ на шаг мастера; `None` — живого черновика нет, дальше обычная
/// подсказка постороннего.
async fn text_step(ctx: &AppContext, user_id: i64, text: &str) -> Result<Option<Screen>> {
    let now = now();
    let draft = match ctx.db.signup_draft(user_id, now).await? {
        Some(draft) => draft,
        None => return Ok(None),
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(Some(Screen::new("Пришлите ответ текстом", none())));
    }
    // `to_lowercase` складывает и кириллицу; `eq_ignore_ascii_case` — нет.
    if text.to_lowercase() == CANCEL_WORD {
        ctx.db.end_signup_draft(user_id).await?;
        return Ok(Some(Screen::new(CANCELLED, none())));
    }
    let screen = match draft.stage {
        SignupStage::Name => match workspace_name(text) {
            Err(_) => Screen::new(NAME_ERROR, none()),
            Ok(name) => {
                if !ctx
                    .db
                    .set_signup_name(user_id, &name, now, expiry(now))
                    .await?
                {
                    stale(ctx, user_id).await?
                } else {
                    zone_screen(ctx, &name)
                }
            }
        },
        SignupStage::Timezone => match workspace_zone(text) {
            Err(refusal) => Screen::new(refusal.text(), none()),
            Ok(zone) => {
                let zone = zone.name();
                if !ctx
                    .db
                    .set_signup_timezone(user_id, zone, now, expiry(now))
                    .await?
                {
                    stale(ctx, user_id).await?
                } else {
                    confirm_screen(draft.name.as_deref().unwrap_or_default(), zone)
                }
            }
        },
        // Лишнее сообщение на подтверждении повторяет экран, но не создаёт кабинет.
        SignupStage::Confirm => match (draft.name.as_deref(), draft.timezone.as_deref()) {
            (Some(name), Some(zone)) => confirm_screen(name, zone),
            _ => Screen::new(STALE, none()),
        },
    };
    Ok(Some(screen))
}

/// Сообщение постороннего в личке: если у него живой черновик, оно принадлежит
/// мастеру. `false` — мастер не участвует, вызывающий показывает обычную подсказку.
pub async fn on_text(
    bot: &Bot,
    msg: &Message,
    ctx: &AppContext,
    role: &Role,
) -> ResponseResult<bool> {
    if !ctx.registration_open || !matches!(role, Role::Stranger) {
        return Ok(false);
    }
    let Some(from) = &msg.from else {
        return Ok(false);
    };
    let Some(text) = msg.text() else {
        return Ok(false);
    };
    let user_id = from.id.0 as i64;
    let screen = match text_step(ctx, user_id, text).await {
        Ok(Some(screen)) => screen,
        Ok(None) => return Ok(false),
        Err(err) => {
            log::error!("Не удалось обработать шаг регистрации {user_id}: {err:#}");
            Screen::new(FAILED, none())
        }
    };
    let has_buttons = !screen.keyboard.inline_keyboard.is_empty();
    let sent = bot
        .send_message(msg.chat.id, screen.text)
        .reply_markup(screen.keyboard)
        .await?;
    // Новый экран с кнопками — новые живые кнопки: кнопки прежнего сообщения
    // больше не двигают черновик. Экран без кнопок (ошибка ввода) оставляет
    // прежний шаг живым, а после отмены строки уже нет.
    if has_buttons {
        if let Err(err) = ctx
            .db
            .set_signup_prompt(user_id, sent.id.0 as i64, now())
            .await
        {
            log::warn!("Не удалось привязать шаг регистрации {user_id} к сообщению: {err:#}");
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Configs;
    use crate::db::Db;
    use crate::models::AppSettings;
    use crate::web::testing;
    use std::sync::Arc;
    use teloxide::types::InlineKeyboardButtonKind;

    fn config() -> Config {
        testing::config().with_behavior(|behavior| {
            behavior.timezone = chrono_tz::Europe::Moscow;
            // Кэш кабинета разбирает строку настроек, поэтому списки должны быть
            // валидными, а не пустыми.
            behavior.reminders = vec![1440];
            behavior.payment_reminders = vec![3];
            behavior.homework_reminders = vec![24];
        })
    }

    fn ctx(base: &Arc<Config>, db: &Db) -> AppContext {
        AppContext::new(
            base.clone(),
            Arc::new(Configs::new(base.clone())),
            db.clone(),
        )
        .with_registration(true)
    }

    async fn seed_tutor(db: &Db) {
        db.bootstrap_owner(testing::TUTOR_ID).await.unwrap();
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-registration-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    /// Строка настроек для проверки неизменности чужого кабинета.
    fn settings(zone: &str) -> AppSettings {
        let mut row = config().behavior().to_row();
        row.timezone = zone.to_string();
        row
    }

    fn buttons(screen: &Screen) -> Vec<(String, String)> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|button| match &button.kind {
                InlineKeyboardButtonKind::CallbackData(data) => (button.text.clone(), data.clone()),
                InlineKeyboardButtonKind::WebApp(_) => (button.text.clone(), "webapp".to_string()),
                other => panic!("unexpected button kind {other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn registration_wizard_saves_name_and_timezone() {
        let (db, path) = open("wizard").await;
        seed_tutor(&db).await;
        db.scoped(testing::TUTOR_ID)
            .ensure_app_settings(&settings("Europe/Kaliningrad"))
            .await
            .unwrap();
        db.upsert_user(&User {
            id: 777,
            username: None,
            name: "Анна Петрова".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());

        // CTA: кнопка макета и приложение вторым путём.
        let cta = signup_welcome(&base);
        assert!(cta.text.starts_with(WELCOME));
        assert!(buttons(&cta).contains(&("Стать репетитором".to_string(), "rg:s".to_string())));
        assert!(
            buttons(&cta)
                .iter()
                .any(|(text, _)| text == "Открыть приложение")
        );

        let ctx = ctx(&base, &db);
        let screen = handle(&ctx, 777, "Анна Петрова", SignupStep::Start, Some(1))
            .await
            .unwrap();
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Name);
        assert_eq!(draft.name.as_deref(), Some("Анна Петрова"));
        assert!(screen.text.contains("Имя для учеников: Анна Петрова"));
        assert!(buttons(&screen).contains(&("Оставить".to_string(), "rg:n".to_string())));
        assert!(buttons(&screen).contains(&("Отмена".to_string(), "rg:x".to_string())));

        let screen = text_step(&ctx, 777, "Иван Петров").await.unwrap().unwrap();
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Timezone);
        assert_eq!(draft.name.as_deref(), Some("Иван Петров"));
        assert!(screen.text.contains("Часовой пояс"));
        let keys = buttons(&screen);
        for index in 0..ZONES.len() {
            assert!(
                keys.contains(&(ZONES[index].0.to_string(), format!("rg:z:{index}"))),
                "{keys:?}"
            );
        }
        assert!(keys.contains(&("Оставить".to_string(), "rg:k".to_string())));
        assert!(keys.contains(&("Отмена".to_string(), "rg:x".to_string())));

        let screen = text_step(&ctx, 777, "Asia/Vladivostok")
            .await
            .unwrap()
            .unwrap();
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Confirm);
        assert_eq!(draft.timezone.as_deref(), Some("Asia/Vladivostok"));
        assert!(screen.text.contains("Создать кабинет «Иван Петров»"));
        assert!(screen.text.contains("Владивосток · Asia/Vladivostok"));
        assert!(buttons(&screen).contains(&("Создать кабинет".to_string(), "rg:c".to_string())));
        assert!(buttons(&screen).contains(&("Отмена".to_string(), "rg:x".to_string())));

        let before = db
            .scoped(testing::TUTOR_ID)
            .app_settings()
            .await
            .unwrap()
            .unwrap();
        let phone_before = db
            .scoped(testing::TUTOR_ID)
            .payment_settings()
            .await
            .unwrap()
            .phone;
        let tutor_before = db.tutor_row(testing::TUTOR_ID).await.unwrap().unwrap();

        let screen = handle(&ctx, 777, "Анна Петрова", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert!(
            screen.text.starts_with("Кабинет «Иван Петров» создан."),
            "{}",
            screen.text
        );

        let tutor = db.tutor_row(777).await.unwrap().unwrap();
        assert_eq!(tutor.status, TutorStatus::Active);
        assert!(tutor.activated_at.is_some());
        assert_eq!(
            db.scalar_test_sql(
                "SELECT COUNT(*) FROM users WHERE id = 777
                   AND role = 'tutor' AND active_tutor_id = 777"
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM payment_settings WHERE owner_id = 777")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.scoped(777)
                .app_settings()
                .await
                .unwrap()
                .unwrap()
                .timezone,
            "Asia/Vladivostok"
        );
        assert!(!db.can_register(777).await.unwrap());
        // Настройки и реквизиты первого кабинета не задеты.
        assert_eq!(
            db.scoped(testing::TUTOR_ID)
                .app_settings()
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            db.scoped(testing::TUTOR_ID)
                .payment_settings()
                .await
                .unwrap()
                .phone,
            phone_before
        );
        assert_eq!(
            db.tutor_row(testing::TUTOR_ID).await.unwrap().unwrap().name,
            tutor_before.name
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn repeated_confirm_returns_same_tutor() {
        let (db, path) = open("wizard-repeat").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 777,
            username: None,
            name: "Анна Петрова".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        handle(&ctx, 777, "Анна Петрова", SignupStep::Start, Some(1))
            .await
            .unwrap();
        text_step(&ctx, 777, "Иван Петров").await.unwrap();
        text_step(&ctx, 777, "Asia/Vladivostok").await.unwrap();
        handle(&ctx, 777, "Анна Петрова", SignupStep::Confirm, Some(1))
            .await
            .unwrap();

        let screen = handle(&ctx, 777, "Анна Петрова", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert!(
            screen.text.starts_with("Кабинет «Иван Петров» уже создан."),
            "{}",
            screen.text
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM tutors WHERE id = 777")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM app_settings WHERE owner_id = 777")
                .await
                .unwrap(),
            1
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stale_confirm_does_not_register() {
        let (db, path) = open("wizard-stale").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 778,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        handle(&ctx, 778, "Пётр", SignupStep::Start, Some(1))
            .await
            .unwrap();
        text_step(&ctx, 778, "Иван Петров").await.unwrap();
        text_step(&ctx, 778, "Asia/Vladivostok").await.unwrap();
        db.end_signup_draft(778).await.unwrap();

        let screen = handle(&ctx, 778, "Пётр", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, STALE);
        assert!(db.tutor_row(778).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn confirm_after_student_invite_is_refused() {
        let (db, path) = open("wizard-role").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 779,
            username: None,
            name: "Ольга".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        handle(&ctx, 779, "Ольга", SignupStep::Start, Some(1))
            .await
            .unwrap();
        text_step(&ctx, 779, "Иван Петров").await.unwrap();
        text_step(&ctx, 779, "Asia/Vladivostok").await.unwrap();
        // Между шагами принято приглашение ученика: роль уже есть.
        testing::student(&db, 779, "Маша").await;

        let screen = handle(&ctx, 779, "Ольга", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, SignupRefusal::ExistingRole.text());
        assert!(db.tutor_row(779).await.unwrap().is_none());
        assert!(db.signup_draft(779, now()).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn cancel_stops_the_wizard() {
        let (db, path) = open("wizard-cancel").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 780,
            username: None,
            name: "Иван".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        handle(&ctx, 780, "Иван", SignupStep::Start, Some(1))
            .await
            .unwrap();

        let screen = handle(&ctx, 780, "Иван", SignupStep::Cancel, Some(1))
            .await
            .unwrap();
        assert!(screen.text.starts_with("Регистрация отменена"));
        assert!(db.signup_draft(780, now()).await.unwrap().is_none());
        // После отмены подтверждение из старого сообщения ничего не создаёт.
        let screen = handle(&ctx, 780, "Иван", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, STALE);
        assert!(db.tutor_row(780).await.unwrap().is_none());

        // Слово «отмена» в чате делает то же самое.
        handle(&ctx, 780, "Иван", SignupStep::Start, Some(1))
            .await
            .unwrap();
        let screen = text_step(&ctx, 780, "Отмена").await.unwrap().unwrap();
        assert!(screen.text.starts_with("Регистрация отменена"));
        assert!(db.signup_draft(780, now()).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn start_refuses_ineligible_user() {
        let (db, path) = open("wizard-ineligible").await;
        seed_tutor(&db).await;
        testing::student(&db, 781, "Маша").await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);

        let screen = handle(&ctx, 781, "Маша", SignupStep::Start, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, SignupRefusal::ExistingRole.text());
        assert!(db.signup_draft(781, now()).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Неделя на экране успеха считается по поясу кабинета: воскресный вечер
    /// UTC — уже понедельник в UTC+14 и ещё воскресенье в UTC−11.
    #[test]
    fn week_boundary_follows_tutor_timezone() {
        use chrono::TimeZone;

        let at = Utc.with_ymd_and_hms(2026, 12, 13, 23, 30, 0).unwrap();
        let base = config().with_behavior(|behavior| {
            behavior.timezone = chrono_tz::Pacific::Pago_Pago;
        });
        let tutor = config().with_behavior(|behavior| {
            behavior.timezone = chrono_tz::Pacific::Kiritimati;
        });
        assert_eq!(
            tutor_week(&tutor, at),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
        );
        assert_eq!(
            tutor_week(&base, at),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()
        );
    }

    /// Кнопки старого сообщения не подтверждают и не отменяют новый черновик.
    #[tokio::test]
    async fn stale_buttons_do_not_touch_new_draft() {
        let (db, path) = open("wizard-stale-buttons").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 782,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);

        // Старый мастер дошёл до подтверждения с кнопками сообщения 1.
        handle(&ctx, 782, "Пётр", SignupStep::Start, Some(1))
            .await
            .unwrap();
        text_step(&ctx, 782, "Иван Петров").await.unwrap();
        text_step(&ctx, 782, "Asia/Vladivostok").await.unwrap();

        // Новый мастер начат кнопкой другого сообщения.
        handle(&ctx, 782, "Пётр", SignupStep::Start, Some(2))
            .await
            .unwrap();

        let screen = handle(&ctx, 782, "Пётр", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, STALE);
        assert_eq!(
            db.signup_draft(782, now()).await.unwrap().unwrap().stage,
            SignupStage::Name
        );
        let screen = handle(&ctx, 782, "Пётр", SignupStep::Cancel, Some(1))
            .await
            .unwrap();
        assert_eq!(screen.text, STALE);
        assert!(db.signup_draft(782, now()).await.unwrap().is_some());
        assert!(db.tutor_row(782).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Слишком длинная подсказка из профиля не проходит шаг имени: бот просит
    /// прислать своё имя, и замена принимается.
    #[tokio::test]
    async fn long_suggested_name_asks_for_replacement() {
        let (db, path) = open("wizard-long-name").await;
        seed_tutor(&db).await;
        let long = "я".repeat(crate::registration::MAX_WORKSPACE_NAME + 1);
        db.upsert_user(&User {
            id: 783,
            username: None,
            name: long.clone(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);

        let screen = handle(&ctx, 783, &long, SignupStep::Start, Some(1))
            .await
            .unwrap();
        assert!(screen.text.contains(&long));
        let screen = handle(&ctx, 783, &long, SignupStep::KeepName, Some(1))
            .await
            .unwrap();
        assert!(screen.text.starts_with(NAME_ERROR), "{}", screen.text);
        assert_eq!(
            db.signup_draft(783, now()).await.unwrap().unwrap().stage,
            SignupStage::Name
        );

        let screen = text_step(&ctx, 783, "Иван Петров").await.unwrap().unwrap();
        assert!(screen.text.contains("Часовой пояс"));
        assert_eq!(
            db.signup_draft(783, now())
                .await
                .unwrap()
                .unwrap()
                .name
                .as_deref(),
            Some("Иван Петров")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Mini App успел создать кабинет с другим именем: подтверждение из чата
    /// идемпотентно и показывает сохранённое имя, а не имя черновика.
    #[tokio::test]
    async fn existing_workspace_name_wins_over_draft() {
        let (db, path) = open("wizard-existing-name").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 784,
            username: None,
            name: "Иван".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        handle(&ctx, 784, "Иван", SignupStep::Start, Some(1))
            .await
            .unwrap();
        text_step(&ctx, 784, "Черновик из чата").await.unwrap();
        text_step(&ctx, 784, "Europe/Moscow").await.unwrap();

        let seed = base.behavior().to_row();
        let workspace = crate::registration::register_tutor(
            &db,
            784,
            "Веб",
            "Имя из Mini App",
            "Asia/Vladivostok",
            &seed,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(workspace.created);

        let screen = handle(&ctx, 784, "Иван", SignupStep::Confirm, Some(1))
            .await
            .unwrap();
        assert!(
            screen
                .text
                .starts_with("Кабинет «Имя из Mini App» уже создан."),
            "{}",
            screen.text
        );
        assert_eq!(
            db.tutor_row(784).await.unwrap().unwrap().name,
            "Имя из Mini App"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
