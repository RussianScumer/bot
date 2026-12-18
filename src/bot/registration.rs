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
use crate::db::SignupStart;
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
                revision: None,
            },
        )]]),
    );
    with_webapp(screen, config.webapp_url.as_ref())
}

/// Одноразовая ревизия попытки: 16 hex-цифр, которые несут все кнопки черновика.
fn fresh_revision() -> u64 {
    rand::random()
}

/// Та же ревизия в виде, в котором её хранит база и `callback_data`.
fn revision_hex(revision: u64) -> String {
    format!("{revision:016x}")
}

/// Ревизия живого черновика из базы; `None` — строка прежней версии.
fn draft_revision(draft: &SignupDraft) -> Option<u64> {
    let revision = draft.revision.as_deref()?;
    u64::from_str_radix(revision, 16).ok()
}

/// Шаг имени: предложенное из профиля имя можно оставить или заменить сообщением.
fn name_screen(revision: u64, name: Option<&str>) -> Screen {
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
                        revision: Some(revision),
                    },
                ),
                button(
                    "Отмена",
                    Action::Signup {
                        step: SignupStep::Cancel,
                        revision: Some(revision),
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
                    revision: Some(revision),
                },
            )]]),
        ),
    }
}

/// Шаг часового пояса: текущий по умолчанию, пять городов и ручной ввод.
fn zone_screen(ctx: &AppContext, revision: u64, name: &str) -> Screen {
    // По умолчанию — env/старт, а не настройки прежнего кабинета в `base`.
    let default = ctx.configs.fallback().timezone.name().to_string();
    let mut rows: Vec<Vec<_>> = ZONES
        .iter()
        .enumerate()
        .map(|(index, (label, _))| {
            button(
                *label,
                Action::Signup {
                    step: SignupStep::Zone(index as u8),
                    revision: Some(revision),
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
            revision: Some(revision),
        },
    )]);
    rows.push(vec![button(
        "Отмена",
        Action::Signup {
            step: SignupStep::Cancel,
            revision: Some(revision),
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
fn confirm_screen(revision: u64, name: &str, zone: &str) -> Screen {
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
                    revision: Some(revision),
                },
            )],
            vec![button(
                "Отмена",
                Action::Signup {
                    step: SignupStep::Cancel,
                    revision: Some(revision),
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
fn current_screen(ctx: &AppContext, draft: &SignupDraft, revision: u64) -> Screen {
    match draft.stage {
        SignupStage::Name => name_screen(revision, draft.name.as_deref()),
        SignupStage::Timezone => match draft.name.as_deref() {
            Some(name) => zone_screen(ctx, revision, name),
            None => Screen::new(STALE, none()),
        },
        SignupStage::Confirm => match (draft.name.as_deref(), draft.timezone.as_deref()) {
            (Some(name), Some(zone)) => confirm_screen(revision, name, zone),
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

/// Живой черновик, чьей попытке и сообщению принадлежит нажатая кнопка. `None` —
/// черновика нет, он истёк, это другая ревизия, шаг сменился или кнопка из
/// другого сообщения: старое нажатие не двигает новый черновик.
async fn live_draft(
    ctx: &AppContext,
    user_id: i64,
    prompt_message_id: i64,
    revision: u64,
) -> Result<Option<SignupDraft>> {
    let revision = revision_hex(revision);
    let draft = ctx.db.signup_draft(user_id, now()).await?;
    Ok(draft.filter(|draft| {
        draft.prompt_message_id == Some(prompt_message_id)
            && draft.revision.as_deref() == Some(revision.as_str())
    }))
}

/// Что сделать с нажатием кнопки мастера. `Ack` — нажатие не совпало с живой
/// попыткой: ответ на callback уже отправлен, сообщение не трогаем, чтобы не
/// стереть клавиатуру текущего шага.
enum Reply {
    /// Экран заменяет нажатое личное сообщение.
    Edit(Screen),
    /// Живой шаг привязан к другому сообщению: отправить новый личный prompt.
    Prompt {
        screen: Screen,
        revision: u64,
        stage: SignupStage,
    },
    /// Черновика нет, он истёк или кнопка из другой ревизии/сообщения.
    Ack,
    /// Нажатие не двигает черновик, но пользователю нужна подсказка: текст
    /// уходит ответом на callback, а сообщение с кнопками остаётся как есть.
    AckWith(&'static str),
}

/// Подсказка из профиля не проходит проверку имени: просим своё, «Отмена» остаётся.
fn invalid_name_screen(revision: u64) -> Screen {
    Screen::new(
        format!("{NAME_ERROR}\nПришлите другое имя одним сообщением."),
        name_screen(revision, None).keyboard,
    )
}

/// «Стать репетитором»: проверяет право и начинает попытку с новой ревизией.
/// Повторное нажатие не перетирает живую попытку: база возвращает её как есть.
async fn start(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    prompt_message_id: i64,
) -> Result<Reply> {
    match ctx.db.tutor_row(user_id).await? {
        Some(tutor) => {
            return match tutor.status {
                TutorStatus::Active => Ok(Reply::Edit(success_screen(ctx, user_id, false).await?)),
                TutorStatus::Suspended => Ok(Reply::Edit(Screen::new(
                    SignupRefusal::Suspended.text(),
                    none(),
                ))),
            };
        }
        None => {}
    }
    if !ctx.db.can_register(user_id).await? {
        return Ok(Reply::Edit(Screen::new(
            SignupRefusal::ExistingRole.text(),
            none(),
        )));
    }
    let telegram_name = telegram_name.trim();
    let name = (!telegram_name.is_empty()).then_some(telegram_name);
    let revision = fresh_revision();
    let now = now();
    match ctx
        .db
        .start_signup_draft(
            user_id,
            name,
            prompt_message_id,
            &revision_hex(revision),
            expiry(now),
        )
        .await?
    {
        SignupStart::Started(draft) => Ok(Reply::Edit(current_screen(ctx, &draft, revision))),
        SignupStart::Live(draft) => {
            let Some(live) = draft_revision(&draft) else {
                // Живой строкой база считает только запись с ревизией.
                return Ok(Reply::Ack);
            };
            let screen = current_screen(ctx, &draft, live);
            if draft.prompt_message_id == Some(prompt_message_id) {
                Ok(Reply::Edit(screen))
            } else {
                Ok(Reply::Prompt {
                    screen,
                    revision: live,
                    stage: draft.stage,
                })
            }
        }
        SignupStart::NoUser => Ok(Reply::Edit(Screen::new("Начните заново: /start", none()))),
    }
}

/// «Оставить» на шаге имени: берёт имя из профиля и переходит к часовому поясу.
/// Слишком длинную подсказку не протаскиваем дальше: просим прислать своё имя.
async fn keep_name(
    ctx: &AppContext,
    user_id: i64,
    prompt_message_id: i64,
    revision: u64,
) -> Result<Reply> {
    let now = now();
    let draft = match live_draft(ctx, user_id, prompt_message_id, revision).await? {
        Some(draft) => draft,
        None => return Ok(Reply::Ack),
    };
    if draft.stage != SignupStage::Name {
        return Ok(Reply::Edit(current_screen(ctx, &draft, revision)));
    }
    let Some(raw) = draft.name.as_deref() else {
        return Ok(Reply::Edit(name_screen(revision, None)));
    };
    let name = match workspace_name(raw) {
        Ok(name) => name,
        Err(_) => return Ok(Reply::Edit(invalid_name_screen(revision))),
    };
    if !ctx
        .db
        .set_signup_name(user_id, &revision_hex(revision), &name, now, expiry(now))
        .await?
    {
        return Ok(Reply::Ack);
    }
    Ok(Reply::Edit(zone_screen(ctx, revision, &name)))
}

/// Город из кнопки (`index`) или «Оставить» (`None`): переходит к подтверждению.
async fn choose_zone(
    ctx: &AppContext,
    user_id: i64,
    index: Option<u8>,
    prompt_message_id: i64,
    revision: u64,
) -> Result<Reply> {
    let now = now();
    let draft = match live_draft(ctx, user_id, prompt_message_id, revision).await? {
        Some(draft) => draft,
        None => return Ok(Reply::Ack),
    };
    if draft.stage != SignupStage::Timezone {
        return Ok(Reply::Edit(current_screen(ctx, &draft, revision)));
    }
    let Some(name) = draft.name.as_deref() else {
        return Ok(Reply::Ack);
    };
    let zone = match index {
        Some(index) => match ZONES.get(index as usize) {
            Some((_, zone)) => zone.to_string(),
            None => return Ok(Reply::Ack),
        },
        None => ctx.configs.fallback().timezone.name().to_string(),
    };
    if !ctx
        .db
        .set_signup_timezone(user_id, &revision_hex(revision), &zone, now, expiry(now))
        .await?
    {
        return Ok(Reply::Ack);
    }
    Ok(Reply::Edit(confirm_screen(revision, name, &zone)))
}

/// «Создать кабинет»: общий провижинер; отказ удаляет черновик этой попытки,
/// повтор идемпотентен. Живость, ревизия и значения черновика проверяются ещё
/// раз под блокировкой самой транзакции.
async fn confirm(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    prompt_message_id: i64,
    revision: u64,
) -> Result<Reply> {
    let draft = match live_draft(ctx, user_id, prompt_message_id, revision).await? {
        Some(draft) => draft,
        None => return Ok(Reply::Ack),
    };
    if draft.stage != SignupStage::Confirm {
        return Ok(Reply::Edit(current_screen(ctx, &draft, revision)));
    }
    if draft.name.is_none() || draft.timezone.is_none() {
        return Ok(Reply::Ack);
    }
    // Умолчания env/старта: настройки прежнего кабинета в базовом конфиге не
    // должны становиться seed нового.
    let seed = ctx.configs.fallback().to_row();
    match provision_draft(
        &ctx.db,
        user_id,
        telegram_name,
        &seed,
        prompt_message_id,
        &revision_hex(revision),
    )
    .await?
    {
        Some(Ok(workspace)) => Ok(Reply::Edit(
            success_screen(ctx, user_id, workspace.created).await?,
        )),
        Some(Err(refusal)) => {
            ctx.db
                .end_signup_draft(user_id, &revision_hex(revision))
                .await?;
            Ok(Reply::Edit(Screen::new(refusal.text(), none())))
        }
        // Отмена или новое начало получили блокировку первыми: не трогаем
        // уже новый черновик и не создаём кабинет.
        None => Ok(Reply::Ack),
    }
}

/// Один шаг мастера. `callback_data` даёт шаг, индекс города и ревизию попытки,
/// а `prompt_message_id` — личное сообщение нажатой кнопки: состояние читается
/// из черновика, поэтому подделанное, старое или присланное без личного
/// сообщения нажатие не создаёт кабинет и не отменяет новый черновик.
async fn handle(
    ctx: &AppContext,
    user_id: i64,
    telegram_name: &str,
    step: SignupStep,
    revision: Option<u64>,
    prompt_message_id: Option<i64>,
) -> Result<Reply> {
    if !ctx.registration_open {
        // Флаг могли выключить между экранами: нажатая клавиатура может быть
        // живой, поэтому отвечаем только подсказкой и не редактируем сообщение.
        return Ok(Reply::AckWith(CLOSED));
    }
    // Кнопки без личного сообщения не двигают мастер; старый черновик без
    // привязки (NULL из прежней версии) сюда же не подходит.
    let Some(prompt_message_id) = prompt_message_id else {
        return Ok(Reply::Ack);
    };
    if matches!(step, SignupStep::Start) {
        return start(ctx, user_id, telegram_name, prompt_message_id).await;
    }
    // Все остальные кнопки несут ревизию попытки; у старой кнопки её нет.
    let Some(revision) = revision else {
        return Ok(Reply::Ack);
    };
    match step {
        SignupStep::Start => unreachable!("начало разобрано выше"),
        SignupStep::KeepName => keep_name(ctx, user_id, prompt_message_id, revision).await,
        SignupStep::Zone(index) => {
            choose_zone(ctx, user_id, Some(index), prompt_message_id, revision).await
        }
        SignupStep::KeepZone => choose_zone(ctx, user_id, None, prompt_message_id, revision).await,
        SignupStep::Confirm => {
            confirm(ctx, user_id, telegram_name, prompt_message_id, revision).await
        }
        SignupStep::Cancel => match live_draft(ctx, user_id, prompt_message_id, revision).await? {
            Some(_) => {
                ctx.db
                    .end_signup_draft(user_id, &revision_hex(revision))
                    .await?;
                Ok(Reply::Edit(Screen::new(CANCELLED, none())))
            }
            None => Ok(Reply::Ack),
        },
    }
}

/// Нажатие кнопки мастера: ответ, экран шага и замена нажатого сообщения.
pub async fn on_callback(
    bot: &Bot,
    q: &CallbackQuery,
    ctx: &AppContext,
    step: SignupStep,
    revision: Option<u64>,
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
    // Живые кнопки принадлежат только сообщению в личке отправителя; нажатие в
    // чужом чате не получает привязку и не двигает черновик.
    let prompt_message_id = q
        .message
        .as_ref()
        .filter(|message| {
            message.chat().is_private() && message.chat().id == ChatId(user_id)
        })
        .map(|message| message.id().0 as i64);
    let reply = handle(
        ctx,
        user_id,
        &q.from.full_name(),
        step,
        revision,
        prompt_message_id,
    )
    .await
    .unwrap_or_else(|err| {
        log::error!("Не удалось обработать шаг регистрации {user_id}: {err:#}");
        // Ошибка чтения черновика ничего не говорит о нажатом сообщении:
        // подсказка вместо правки, чтобы не стереть живые кнопки.
        Reply::AckWith(FAILED)
    });
    // Нажатие, не совпавшее с живым черновиком, получает только ответ на
    // callback: нажатое сообщение не трогаем, иначе сотрём клавиатуру шага.
    match reply {
        Reply::Ack => {
            flow::answer(bot, q, None).await;
            Ok(())
        }
        Reply::AckWith(text) => {
            flow::answer(bot, q, Some(text)).await;
            Ok(())
        }
        Reply::Edit(screen) => {
            flow::answer(bot, q, None).await;
            match &q.message {
                Some(message) if message.chat().id == ChatId(user_id) => {
                    flow::edit(bot, message.chat().id, message.id(), screen).await
                }
                _ => {
                    bot.send_message(ChatId(user_id), screen.text)
                        .reply_markup(screen.keyboard)
                        .await?;
                    Ok(())
                }
            }
        }
        // Живой шаг уже в другом сообщении: новый prompt не переиспользует
        // нажатое сообщение, а привязка не даёт старым кнопкам его двигать.
        Reply::Prompt {
            screen,
            revision,
            stage,
        } => {
            flow::answer(bot, q, None).await;
            let sent = bot
                .send_message(ChatId(user_id), screen.text)
                .reply_markup(screen.keyboard)
                .await?;
            if let Err(err) = ctx
                .db
                .set_signup_prompt(
                    user_id,
                    &revision_hex(revision),
                    stage,
                    sent.id.0 as i64,
                    now(),
                )
                .await
            {
                log::warn!("Не удалось привязать шаг регистрации {user_id} к сообщению: {err:#}");
            }
            Ok(())
        }
    }
}

/// Экран текстового шага и, если на нём есть кнопки, привязка к ревизии,
/// которая его произвела, и ожидаемому шагу.
struct TextReply {
    screen: Screen,
    prompt: Option<(String, SignupStage)>,
}

impl TextReply {
    /// Ответ без кнопок: прежние живые кнопки остаются.
    fn plain(screen: Screen) -> TextReply {
        TextReply {
            screen,
            prompt: None,
        }
    }

    /// Экран нового шага: его кнопки принадлежат этой ревизии и этому шагу.
    fn step(screen: Screen, revision: u64, stage: SignupStage) -> TextReply {
        TextReply {
            screen,
            prompt: Some((revision_hex(revision), stage)),
        }
    }
}

/// Текстовый ответ на шаг мастера; `None` — живого черновика нет, дальше обычная
/// подсказка постороннего.
async fn text_step(ctx: &AppContext, user_id: i64, text: &str) -> Result<Option<TextReply>> {
    let now = now();
    let draft = match ctx.db.signup_draft(user_id, now).await? {
        Some(draft) => draft,
        None => return Ok(None),
    };
    // Строка прежней версии без ревизии или привязки не участвует в мастере.
    let Some(revision) = draft_revision(&draft) else {
        return Ok(Some(TextReply::plain(Screen::new(STALE, none()))));
    };
    if draft.prompt_message_id.is_none() {
        return Ok(Some(TextReply::plain(Screen::new(STALE, none()))));
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(Some(TextReply::plain(Screen::new(
            "Пришлите ответ текстом",
            none(),
        ))));
    }
    // `to_lowercase` складывает и кириллицу; `eq_ignore_ascii_case` — нет.
    if text.to_lowercase() == CANCEL_WORD {
        let ended = ctx
            .db
            .end_signup_draft(user_id, &revision_hex(revision))
            .await?;
        let screen = if ended {
            Screen::new(CANCELLED, none())
        } else {
            stale(ctx, user_id).await?
        };
        return Ok(Some(TextReply::plain(screen)));
    }
    let reply = match draft.stage {
        SignupStage::Name => match workspace_name(text) {
            Err(_) => TextReply::plain(Screen::new(NAME_ERROR, none())),
            Ok(name) => {
                if !ctx
                    .db
                    .set_signup_name(user_id, &revision_hex(revision), &name, now, expiry(now))
                    .await?
                {
                    TextReply::plain(stale(ctx, user_id).await?)
                } else {
                    TextReply::step(
                        zone_screen(ctx, revision, &name),
                        revision,
                        SignupStage::Timezone,
                    )
                }
            }
        },
        SignupStage::Timezone => match workspace_zone(text) {
            Err(refusal) => TextReply::plain(Screen::new(refusal.text(), none())),
            Ok(zone) => {
                let zone = zone.name();
                if !ctx
                    .db
                    .set_signup_timezone(user_id, &revision_hex(revision), zone, now, expiry(now))
                    .await?
                {
                    TextReply::plain(stale(ctx, user_id).await?)
                } else {
                    match draft.name.as_deref() {
                        Some(name) => TextReply::step(
                            confirm_screen(revision, name, zone),
                            revision,
                            SignupStage::Confirm,
                        ),
                        None => TextReply::plain(Screen::new(STALE, none())),
                    }
                }
            }
        },
        // Лишнее сообщение на подтверждении повторяет экран, но не создаёт кабинет.
        SignupStage::Confirm => match (draft.name.as_deref(), draft.timezone.as_deref()) {
            (Some(name), Some(zone)) => TextReply::step(
                confirm_screen(revision, name, zone),
                revision,
                SignupStage::Confirm,
            ),
            _ => TextReply::plain(Screen::new(STALE, none())),
        },
    };
    Ok(Some(reply))
}

/// Сообщение постороннего в личке: если у него живой черновик, оно принадлежит
/// мастеру. `false` — мастер не участвует, вызывающий показывает обычную подсказку.
pub async fn on_text(
    bot: &Bot,
    msg: &Message,
    ctx: &AppContext,
    role: &Role,
) -> ResponseResult<bool> {
    let Some(from) = &msg.from else {
        return Ok(false);
    };
    let user_id = from.id.0 as i64;
    if !msg.chat.is_private() || msg.chat.id != ChatId(user_id) {
        return Ok(false);
    }
    if !ctx.registration_open || !matches!(role, Role::Stranger) {
        return Ok(false);
    }
    let Some(text) = msg.text() else {
        return Ok(false);
    };
    let reply = match text_step(ctx, user_id, text).await {
        Ok(Some(reply)) => reply,
        Ok(None) => return Ok(false),
        Err(err) => {
            log::error!("Не удалось обработать шаг регистрации {user_id}: {err:#}");
            TextReply::plain(Screen::new(FAILED, none()))
        }
    };
    let sent = bot
        .send_message(msg.chat.id, reply.screen.text)
        .reply_markup(reply.screen.keyboard)
        .await?;
    // Новый экран с кнопками — новые живые кнопки: привязка идёт только к той
    // ревизии, что произвела экран, и к ожидаемому шагу; запоздавшая отправка
    // не привяжется к новой попытке. Экран без кнопок оставляет прежний шаг.
    if let Some((revision, stage)) = reply.prompt {
        if let Err(err) = ctx
            .db
            .set_signup_prompt(user_id, &revision, stage, sent.id.0 as i64, now())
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
    use axum::response::IntoResponse;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use teloxide::types::{CallbackQuery, InlineKeyboardButtonKind};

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

    /// Ревизия живого черновика в тесте: так кнопки продолжают ту же попытку.
    async fn live_revision(db: &Db, user_id: i64) -> u64 {
        let draft = db.signup_draft(user_id, now()).await.unwrap().unwrap();
        draft_revision(&draft).unwrap()
    }

    /// Экран, которым нажатие заменяет своё сообщение; stale-нажатия сюда не
    /// проходят — для них есть отдельные проверки `Reply::Ack`.
    fn edited(reply: Reply) -> Screen {
        match reply {
            Reply::Edit(screen) => screen,
            Reply::Prompt { .. } => panic!("неожиданный новый prompt"),
            Reply::Ack => panic!("нажатие не должно быть stale"),
            Reply::AckWith(_) => panic!("нажатие не должно быть stale"),
        }
    }

    /// Поддельный Bot API для нажатий мастера: записывает answer/edit/send.
    async fn callback_stub(log: Arc<Mutex<Vec<(String, Value)>>>) -> url::Url {
        let app =
            axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
                let log = log.clone();
                async move {
                    let path = uri.path().to_ascii_lowercase();
                    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    if path.ends_with("/answercallbackquery") {
                        log.lock().unwrap().push(("answer".to_string(), value));
                        axum::Json(json!({"ok": true, "result": true})).into_response()
                    } else if path.ends_with("/editmessagetext") {
                        log.lock().unwrap().push(("edit".to_string(), value));
                        axum::Json(json!({"ok": true, "result": {
                            "message_id": 1, "date": 0,
                            "chat": {"id": 1, "type": "private"}, "text": "",
                        }}))
                        .into_response()
                    } else if path.ends_with("/sendmessage") {
                        log.lock().unwrap().push(("send".to_string(), value));
                        axum::Json(json!({"ok": true, "result": {
                            "message_id": 2, "date": 0,
                            "chat": {"id": 1, "type": "private"}, "text": "",
                        }}))
                        .into_response()
                    } else {
                        axum::Json(json!({
                            "ok": false, "error_code": 400,
                            "description": "Bad Request: stub",
                        }))
                        .into_response()
                    }
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url::Url::parse(&format!("http://{addr}/")).unwrap()
    }

    /// Нажатие кнопки в личке; `message_id` — сообщение, которое бот редактирует.
    fn query(user_id: i64, data: &str, message_id: i64) -> CallbackQuery {
        serde_json::from_value(json!({
            "id": "q1",
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat_instance": "ci",
            "data": data,
            "message": {
                "message_id": message_id, "date": 1,
                "chat": {"id": user_id, "type": "private"},
            },
        }))
        .unwrap()
    }

    /// Текстовое сообщение в группе.
    fn group_text_message(user_id: i64, chat_id: i64, text: &str) -> Message {
        serde_json::from_value(json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": chat_id, "type": "group", "title": "Группа"},
            "date": 1,
            "text": text,
        }))
        .unwrap()
    }

    /// Нажатие кнопки мастера на сообщении в группе.
    fn group_query(user_id: i64, data: &str, message_id: i64) -> CallbackQuery {
        serde_json::from_value(json!({
            "id": "q1",
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat_instance": "ci",
            "data": data,
            "message": {
                "message_id": message_id, "date": 1,
                "chat": {"id": -100, "type": "group"},
            },
        }))
        .unwrap()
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
        let screen = edited(
            handle(&ctx, 777, "Анна Петрова", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Name);
        assert_eq!(draft.name.as_deref(), Some("Анна Петрова"));
        let revision = draft_revision(&draft).unwrap();
        let rev = revision_hex(revision);
        assert!(screen.text.contains("Имя для учеников: Анна Петрова"));
        assert!(buttons(&screen).contains(&("Оставить".to_string(), format!("rg:n:{rev}"))));
        assert!(buttons(&screen).contains(&("Отмена".to_string(), format!("rg:x:{rev}"))));

        let screen = text_step(&ctx, 777, "Иван Петров")
            .await
            .unwrap()
            .unwrap()
            .screen;
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Timezone);
        assert_eq!(draft.name.as_deref(), Some("Иван Петров"));
        assert_eq!(draft_revision(&draft), Some(revision));
        assert!(screen.text.contains("Часовой пояс"));
        let keys = buttons(&screen);
        for index in 0..ZONES.len() {
            assert!(
                keys.contains(&(ZONES[index].0.to_string(), format!("rg:z:{index}:{rev}"))),
                "{keys:?}"
            );
        }
        assert!(keys.contains(&("Оставить".to_string(), format!("rg:k:{rev}"))));
        assert!(keys.contains(&("Отмена".to_string(), format!("rg:x:{rev}"))));

        let screen = text_step(&ctx, 777, "Asia/Vladivostok")
            .await
            .unwrap()
            .unwrap()
            .screen;
        let draft = db.signup_draft(777, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Confirm);
        assert_eq!(draft.timezone.as_deref(), Some("Asia/Vladivostok"));
        assert!(screen.text.contains("Создать кабинет «Иван Петров»"));
        assert!(screen.text.contains("Владивосток · Asia/Vladivostok"));
        assert!(buttons(&screen).contains(&("Создать кабинет".to_string(), format!("rg:c:{rev}"))));
        assert!(buttons(&screen).contains(&("Отмена".to_string(), format!("rg:x:{rev}"))));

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

        let screen = edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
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
    async fn confirm_seed_uses_env_defaults_not_stored_base() {
        let (db, path) = open("wizard-env-defaults").await;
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
        // Настройки прежнего кабинета в базовом конфиге отличаются от env-умолчания,
        // зафиксированного кэшем при старте.
        base.set_behavior(crate::config::BehaviorSettings {
            timezone: chrono_tz::Europe::Moscow,
            day_start: chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            day_end: chrono::NaiveTime::from_hms_opt(20, 0, 0).unwrap(),
            step_minutes: 30,
            lesson_minutes: 45,
            reminders: vec![60],
            payment_reminders: vec![7],
            homework_reminders: vec![12],
            ..crate::config::BehaviorSettings::test_default()
        });

        edited(
            handle(&ctx, 777, "Анна Петрова", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 777).await;
        text_step(&ctx, 777, "Иван Петров").await.unwrap();
        text_step(&ctx, 777, "Asia/Vladivostok").await.unwrap();
        edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );

        let mut expected = ctx.configs.fallback().to_row();
        expected.timezone = "Asia/Vladivostok".to_string();
        assert_eq!(
            db.scoped(777).app_settings().await.unwrap().unwrap(),
            expected
        );
        // Списки — env-умолчания, а не 60/7/12 прежнего кабинета.
        assert_eq!(expected.reminder_minutes, "1440");
        assert_eq!(expected.payment_reminder_days, "3");
        assert_eq!(expected.homework_reminder_hours, "24");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Шаг часового пояса показывает env-умолчание и «Оставить» сохраняет его,
    /// даже если в базовом конфиге лежат настройки прежнего кабинета.
    #[tokio::test]
    async fn keep_zone_uses_env_defaults_not_stored_base() {
        let (db, path) = open("wizard-keep-env").await;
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
        // Настройки прежнего кабинета в базовом конфиге отличаются от env-умолчания,
        // зафиксированного кэшем при старте.
        base.set_behavior(crate::config::BehaviorSettings {
            timezone: chrono_tz::Asia::Yekaterinburg,
            day_start: chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            day_end: chrono::NaiveTime::from_hms_opt(20, 0, 0).unwrap(),
            step_minutes: 30,
            lesson_minutes: 45,
            reminders: vec![60],
            payment_reminders: vec![7],
            homework_reminders: vec![12],
            ..crate::config::BehaviorSettings::test_default()
        });

        edited(
            handle(&ctx, 777, "Анна Петрова", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 777).await;
        let screen = text_step(&ctx, 777, "Иван Петров")
            .await
            .unwrap()
            .unwrap()
            .screen;
        // Экран показывает env-умолчание (Москва), а не прежний кабинет.
        assert!(screen.text.contains("Москва · Europe/Moscow"), "{}", screen.text);
        assert!(!screen.text.contains("Екатеринбург"), "{}", screen.text);

        let screen = edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::KeepZone,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
        assert!(screen.text.contains("Москва · Europe/Moscow"), "{}", screen.text);
        edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            db.scoped(777)
                .app_settings()
                .await
                .unwrap()
                .unwrap()
                .timezone,
            "Europe/Moscow"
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
        edited(
            handle(&ctx, 777, "Анна Петрова", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 777).await;
        text_step(&ctx, 777, "Иван Петров").await.unwrap();
        text_step(&ctx, 777, "Asia/Vladivostok").await.unwrap();
        edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );

        let screen = edited(
            handle(
                &ctx,
                777,
                "Анна Петрова",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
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
        edited(
            handle(&ctx, 778, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 778).await;
        text_step(&ctx, 778, "Иван Петров").await.unwrap();
        text_step(&ctx, 778, "Asia/Vladivostok").await.unwrap();
        db.end_signup_draft(778, &revision_hex(revision))
            .await
            .unwrap();

        assert!(matches!(
            handle(
                &ctx,
                778,
                "Пётр",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
            Reply::Ack
        ));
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
        edited(
            handle(&ctx, 779, "Ольга", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 779).await;
        text_step(&ctx, 779, "Иван Петров").await.unwrap();
        text_step(&ctx, 779, "Asia/Vladivostok").await.unwrap();
        // Между шагами принято приглашение ученика: роль уже есть.
        testing::student(&db, 779, "Маша").await;

        let screen = edited(
            handle(
                &ctx,
                779,
                "Ольга",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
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
        edited(
            handle(&ctx, 780, "Иван", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 780).await;

        let screen = edited(
            handle(
                &ctx,
                780,
                "Иван",
                SignupStep::Cancel,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
        assert!(screen.text.starts_with("Регистрация отменена"));
        assert!(db.signup_draft(780, now()).await.unwrap().is_none());
        // После отмены подтверждение из старого сообщения ничего не создаёт.
        assert!(matches!(
            handle(
                &ctx,
                780,
                "Иван",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
            Reply::Ack
        ));
        assert!(db.tutor_row(780).await.unwrap().is_none());

        // Слово «отмена» в чате делает то же самое.
        edited(
            handle(&ctx, 780, "Иван", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let screen = text_step(&ctx, 780, "Отмена")
            .await
            .unwrap()
            .unwrap()
            .screen;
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

        let screen = edited(
            handle(&ctx, 781, "Маша", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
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

    /// Кнопки прежнего сообщения не подтверждают и не отменяют новый черновик.
    /// Старая ревизия на сообщении живого шага тоже получает только ответ на
    /// callback: текущую клавиатуру не подменяем.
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
        edited(
            handle(&ctx, 782, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let old = live_revision(&db, 782).await;
        text_step(&ctx, 782, "Иван Петров").await.unwrap();
        text_step(&ctx, 782, "Asia/Vladivostok").await.unwrap();

        // Попытку отменили, и новый мастер начат кнопкой другого сообщения.
        edited(
            handle(&ctx, 782, "Пётр", SignupStep::Cancel, Some(old), Some(1))
                .await
                .unwrap(),
        );
        edited(
            handle(&ctx, 782, "Пётр", SignupStep::Start, None, Some(2))
                .await
                .unwrap(),
        );
        let new = live_revision(&db, 782).await;
        assert_ne!(old, new);

        // Старая ревизия на сообщении живого шага не подтверждает и не отменяет.
        assert!(matches!(
            handle(&ctx, 782, "Пётр", SignupStep::Confirm, Some(old), Some(2),)
                .await
                .unwrap(),
            Reply::Ack
        ));
        assert!(matches!(
            handle(&ctx, 782, "Пётр", SignupStep::Cancel, Some(old), Some(2),)
                .await
                .unwrap(),
            Reply::Ack
        ));
        // Старое сообщение тоже ничего не двигает.
        assert!(matches!(
            handle(&ctx, 782, "Пётр", SignupStep::Confirm, Some(old), Some(1),)
                .await
                .unwrap(),
            Reply::Ack
        ));
        // Кнопка прежней версии без ревизии безопасно подтверждается и молчит.
        assert!(matches!(
            handle(&ctx, 782, "Пётр", SignupStep::Confirm, None, Some(2),)
                .await
                .unwrap(),
            Reply::Ack
        ));
        let draft = db.signup_draft(782, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Name);
        assert_eq!(draft_revision(&draft), Some(new));
        assert!(db.tutor_row(782).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Повторное начало из другого сообщения не сбрасывает живой шаг: бот шлёт
    /// новый личный prompt и переносит привязку на него, оставляя ревизию и шаг.
    #[tokio::test]
    async fn replayed_start_from_other_message_moves_the_live_prompt() {
        let (db, path) = open("wizard-replayed-prompt").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 788,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        edited(
            handle(&ctx, 788, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let live = live_revision(&db, 788).await;

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        on_callback(&bot, &query(788, "rg:s", 2), &ctx, SignupStep::Start, None)
            .await
            .unwrap();

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2, "ответ на callback и новый личный prompt");
        assert_eq!(log[0].0, "answer");
        assert_eq!(log[1].0, "send");
        let keys = log[1].1["reply_markup"]["inline_keyboard"].clone();
        assert!(
            keys.to_string()
                .contains(&format!("rg:n:{}", revision_hex(live))),
            "{keys}"
        );
        drop(log);
        let draft = db.signup_draft(788, now()).await.unwrap().unwrap();
        assert_eq!(draft.prompt_message_id, Some(2));
        assert_eq!(draft_revision(&draft), Some(live));
        assert_eq!(draft.stage, SignupStage::Name);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Старое нажатие со старой ревизией на сообщении живого шага не вызывает
    /// `editMessageText`: текущая клавиатура остаётся, черновик не меняется.
    #[tokio::test]
    async fn stale_callback_does_not_edit_the_live_message() {
        let (db, path) = open("wizard-stale-edit").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 787,
            username: None,
            name: "Иван".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        edited(
            handle(&ctx, 787, "Иван", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let live = live_revision(&db, 787).await;
        text_step(&ctx, 787, "Иван Петров").await.unwrap();
        text_step(&ctx, 787, "Asia/Vladivostok").await.unwrap();
        let before = db.signup_draft(787, now()).await.unwrap().unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        let stale = live.wrapping_add(1);
        on_callback(
            &bot,
            &query(787, &format!("rg:c:{}", revision_hex(stale)), 1),
            &ctx,
            SignupStep::Confirm,
            Some(stale),
        )
        .await
        .unwrap();

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1, "ожидался только ответ на callback");
        assert_eq!(log[0].0, "answer");
        drop(log);
        assert_eq!(db.signup_draft(787, now()).await.unwrap().unwrap(), before);
        assert!(db.tutor_row(787).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Закрытый флагом мастер не редактирует нажатое сообщение: его клавиатура
    /// может принадлежать живому черновику, поэтому остаётся только подсказка.
    #[tokio::test]
    async fn closed_gate_callback_only_answers() {
        let (db, path) = open("wizard-closed").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 790,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db).with_registration(false);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        on_callback(&bot, &query(790, "rg:s", 1), &ctx, SignupStep::Start, None)
            .await
            .unwrap();

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1, "ожидалась только подсказка callback");
        assert_eq!(log[0].0, "answer");
        assert_eq!(log[0].1["text"], CLOSED);
        drop(log);
        assert!(db.signup_draft(790, now()).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Ошибка чтения черновика не трогает нажатое сообщение: пользователь
    /// получает подсказку, а живые кнопки остаются на месте.
    #[tokio::test]
    async fn draft_lookup_error_keeps_the_pressed_message() {
        let (db, path) = open("wizard-lookup-error").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 791,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        edited(
            handle(&ctx, 791, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let live = live_revision(&db, 791).await;
        db.exec_test_sql("ALTER TABLE signup_drafts RENAME TO signup_drafts_hidden")
            .await
            .unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        on_callback(
            &bot,
            &query(791, &format!("rg:c:{}", revision_hex(live)), 1),
            &ctx,
            SignupStep::Confirm,
            Some(live),
        )
        .await
        .unwrap();

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1, "ошибка чтения не должна редактировать сообщение");
        assert_eq!(log[0].0, "answer");
        assert_eq!(log[0].1["text"], FAILED);
        drop(log);

        // Черновик и его кнопка не тронуты: таблица возвращается на место.
        db.exec_test_sql("ALTER TABLE signup_drafts_hidden RENAME TO signup_drafts")
            .await
            .unwrap();
        assert_eq!(
            db.signup_draft(791, now()).await.unwrap().unwrap().prompt_message_id,
            Some(1)
        );
        assert!(db.tutor_row(791).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Повторное «Стать репетитором» из того же сообщения не перетирает живую
    /// попытку: ревизия, шаг и введённые значения остаются, экран показывает
    /// текущий шаг с теми же кнопками.
    #[tokio::test]
    async fn replayed_start_same_prompt_keeps_the_live_draft() {
        let (db, path) = open("wizard-replayed-start").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 785,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);

        edited(
            handle(&ctx, 785, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let live = live_revision(&db, 785).await;
        text_step(&ctx, 785, "Иван Петров").await.unwrap();
        text_step(&ctx, 785, "Asia/Vladivostok").await.unwrap();
        let before = db.signup_draft(785, now()).await.unwrap().unwrap();

        // Запоздавшее нажатие начала из того же сообщения — тот же живой шаг.
        let screen = edited(
            handle(&ctx, 785, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        assert!(
            screen.text.contains("Создать кабинет «Иван Петров»"),
            "{}",
            screen.text
        );
        assert!(buttons(&screen).contains(&(
            "Создать кабинет".to_string(),
            format!("rg:c:{}", revision_hex(live))
        )));
        let after = db.signup_draft(785, now()).await.unwrap().unwrap();
        assert_eq!(after, before);
        assert_eq!(draft_revision(&after), Some(live));

        // Кнопка подтверждения той же попытки по-прежнему действует.
        let screen = edited(
            handle(&ctx, 785, "Пётр", SignupStep::Confirm, Some(live), Some(1))
                .await
                .unwrap(),
        );
        assert!(screen.text.starts_with("Кабинет «Иван Петров» создан."));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Кнопка без личного сообщения (или с NULL из прежней версии) не двигает
    /// мастер и не создаёт кабинет.
    #[tokio::test]
    async fn callback_without_private_prompt_is_stale() {
        let (db, path) = open("wizard-no-prompt").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 786,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);

        assert!(matches!(
            handle(&ctx, 786, "Пётр", SignupStep::Start, None, None)
                .await
                .unwrap(),
            Reply::Ack
        ));
        assert!(db.signup_draft(786, now()).await.unwrap().is_none());

        // Строка прежней версии: привязки и ревизии нет.
        let now = now();
        db.start_signup_draft(786, Some("Старое"), 1, "0000000000000001", expiry(now))
            .await
            .unwrap();
        db.exec_test_sql(
            "UPDATE signup_drafts
                SET stage = 'confirm', timezone = 'Europe/Moscow',
                    prompt_message_id = NULL, revision = NULL
              WHERE user_id = 786",
        )
        .await
        .unwrap();
        assert!(matches!(
            handle(&ctx, 786, "Пётр", SignupStep::Confirm, Some(1), Some(1),)
                .await
                .unwrap(),
            Reply::Ack
        ));
        assert!(db.tutor_row(786).await.unwrap().is_none());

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

        let screen = edited(
            handle(&ctx, 783, &long, SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 783).await;
        assert!(screen.text.contains(&long));
        let screen = edited(
            handle(
                &ctx,
                783,
                &long,
                SignupStep::KeepName,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
        assert!(screen.text.starts_with(NAME_ERROR), "{}", screen.text);
        // «Отмена» на экране ошибки несёт ту же ревизию.
        assert!(buttons(&screen).contains(&(
            "Отмена".to_string(),
            format!("rg:x:{}", revision_hex(revision))
        )));
        assert_eq!(
            db.signup_draft(783, now()).await.unwrap().unwrap().stage,
            SignupStage::Name
        );

        let screen = text_step(&ctx, 783, "Иван Петров")
            .await
            .unwrap()
            .unwrap()
            .screen;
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
        edited(
            handle(&ctx, 784, "Иван", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let revision = live_revision(&db, 784).await;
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

        let screen = edited(
            handle(
                &ctx,
                784,
                "Иван",
                SignupStep::Confirm,
                Some(revision),
                Some(1),
            )
            .await
            .unwrap(),
        );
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

    #[tokio::test]
    async fn signup_group_text_does_not_touch_draft() {
        let (db, path) = open("wizard-group-text").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 792,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        edited(
            handle(&ctx, 792, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        let before = db.signup_draft(792, now()).await.unwrap().unwrap();
        let revision = draft_revision(&before).unwrap();
        let rev = revision_hex(revision);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        assert!(
            !on_text(
                &bot,
                &group_text_message(792, -100, "Групповое имя"),
                &ctx,
                &Role::Stranger,
            )
            .await
            .unwrap()
        );
        assert!(log.lock().unwrap().is_empty());
        let draft = db.signup_draft(792, now()).await.unwrap().unwrap();
        assert_eq!(draft, before);
        assert_eq!(draft.stage, SignupStage::Name);
        assert_eq!(draft.name.as_deref(), Some("Пётр"));
        assert_eq!(draft.prompt_message_id, Some(1));
        assert_eq!(draft.revision.as_deref(), Some(rev.as_str()));
        assert!(db.tutor_row(792).await.unwrap().is_none());

        // Чужой личный чат от того же пользователя тоже не двигает черновик.
        let foreign: Message = serde_json::from_value(json!({
            "message_id": 1,
            "from": {"id": 792, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": 999, "type": "private", "first_name": "Другой"},
            "date": 1,
            "text": "Чужое имя",
        }))
        .unwrap();
        assert!(
            !on_text(&bot, &foreign, &ctx, &Role::Stranger)
                .await
                .unwrap()
        );
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(db.signup_draft(792, now()).await.unwrap(), Some(before.clone()));
        assert!(db.tutor_row(792).await.unwrap().is_none());

        // Посторонний в группе без черновика тоже ничего не создаёт.
        assert!(
            !on_text(
                &bot,
                &group_text_message(793, -100, "Групповое имя"),
                &ctx,
                &Role::Stranger,
            )
            .await
            .unwrap()
        );
        assert!(log.lock().unwrap().is_empty());
        assert!(db.signup_draft(793, now()).await.unwrap().is_none());

        // В личке владельца тот же текст по-прежнему двигает мастер.
        let owner: Message = serde_json::from_value(json!({
            "message_id": 1,
            "from": {"id": 792, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": 792, "type": "private", "first_name": "Тест"},
            "date": 1,
            "text": "Иван Петров",
        }))
        .unwrap();
        assert!(
            on_text(&bot, &owner, &ctx, &Role::Stranger)
                .await
                .unwrap()
        );
        let entries = log.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "send");
        assert_eq!(entries[0].1["chat_id"], 792);
        assert!(
            entries[0].1["text"]
                .as_str()
                .unwrap()
                .contains("Часовой пояс"),
            "{:?}",
            entries[0].1
        );
        drop(entries);
        let draft = db.signup_draft(792, now()).await.unwrap().unwrap();
        assert_eq!(draft.stage, SignupStage::Timezone);
        assert_eq!(draft.name.as_deref(), Some("Иван Петров"));
        assert_eq!(draft_revision(&draft), Some(revision));
        assert_eq!(draft.prompt_message_id, Some(2));
        assert!(db.tutor_row(792).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_signup_callback_is_refused_and_keeps_draft() {
        let (db, path) = open("wizard-group-callback").await;
        seed_tutor(&db).await;
        db.upsert_user(&User {
            id: 794,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        let base = Arc::new(config());
        let wizard_ctx = ctx(&base, &db);
        edited(
            handle(&wizard_ctx, 794, "Пётр", SignupStep::Start, None, Some(1))
                .await
                .unwrap(),
        );
        text_step(&wizard_ctx, 794, "Иван Петров").await.unwrap();
        text_step(&wizard_ctx, 794, "Asia/Vladivostok").await.unwrap();
        let before = db.signup_draft(794, now()).await.unwrap().unwrap();
        let revision = draft_revision(&before).unwrap();
        let rev = revision_hex(revision);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        flow::on_callback(
            bot.clone(),
            group_query(794, &format!("rg:c:{rev}"), 1),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        {
            let entries = log.lock().unwrap();
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert_eq!(entries[0].0, "answer");
            assert_eq!(
                entries[0].1["text"],
                "Кнопки кабинета работают только в личном чате с ботом"
            );
        }
        assert_eq!(db.signup_draft(794, now()).await.unwrap(), Some(before.clone()));
        assert!(db.tutor_row(794).await.unwrap().is_none());

        // Прямой вызов обработчика мастера тоже не принимает групповое сообщение.
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        on_callback(
            &bot,
            &group_query(794, &format!("rg:c:{rev}"), 1),
            &wizard_ctx,
            SignupStep::Confirm,
            Some(revision),
        )
        .await
        .unwrap();
        {
            let entries = log.lock().unwrap();
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert_eq!(entries[0].0, "answer");
            assert!(entries[0].1["text"].is_null(), "{entries:?}");
        }
        assert_eq!(db.signup_draft(794, now()).await.unwrap(), Some(before));
        assert!(db.tutor_row(794).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
