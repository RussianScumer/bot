use super::role::Role;
use super::{flow, keyboards, lessons};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::invite::{self, InviteError};
use crate::models::{Student, User, Who};
use crate::notify;
use crate::schedule::week_start;
use crate::text;
use chrono::{NaiveDate, Utc};
use std::sync::Arc;
use teloxide::{
    prelude::*,
    types::{BotCommand, InlineKeyboardMarkup},
    utils::command::BotCommands,
};

#[derive(BotCommands, PartialEq, Clone)]
#[command(rename_rule = "lowercase")]
pub enum Command {
    /// Начало работы
    Start(String),
    /// Помощь
    Help,
    /// Добавить урок
    Add,
    /// Создать группу и записать её на занятие: название
    AddGroup(String),
    /// Расписание на неделю
    Week,
    /// Мои уроки: ученику ближайшие, репетитору на сегодня
    My,
    /// Добавить ученика: @username или id, опционально добавить имя
    AddStudent(String),
    /// Показать всех учеников
    Students,
    /// Удалить ученика: @username или id
    DelStudent(String),
    /// Список пользователей писавших боту
    Users,
    /// Ссылка приглашение для ученика: имя, комментарий
    Invite(String),
}

impl Command {
    /// Единственное место, где перечислены команды репетитора.
    pub fn is_tutor_only(&self) -> bool {
        matches!(
            self,
            Command::Add
                | Command::AddGroup(_)
                | Command::Week
                | Command::AddStudent(_)
                | Command::Students
                | Command::DelStudent(_)
                | Command::Users
                | Command::Invite(_)
        )
    }

    /// Команды, доступные всем: всё, кроме команд репетитора.
    pub fn public_commands() -> Vec<BotCommand> {
        Command::bot_commands()
            .into_iter()
            .filter(|c| Command::parse(&c.command, "").is_ok_and(|cmd| !cmd.is_tutor_only()))
            .collect()
    }

    pub fn help_text(commands: &[BotCommand]) -> String {
        commands
            .iter()
            .map(|c| format!("{} — {}", c.command, c.description))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Кто ученик: по @username или по числовому Telegram id.
#[derive(Debug, PartialEq)]
pub enum StudentRef<'a> {
    Username(&'a str),
    Id(i64),
}

/// Разбирает аргументы `/addstudent <@username|id> [имя]`.
/// Имя `None`, если его не указали: тогда берётся имя из Telegram.
pub fn parse_add_student(args: &str) -> Result<(StudentRef<'_>, Option<&str>), &'static str> {
    const USAGE: &str = "Использование: /addstudent @username [имя] или /addstudent <id> [имя]";

    let args = args.trim();
    let (who, name) = match args.split_once(' ') {
        Some((who, name)) => (who, Some(name)),
        None => (args, None),
    };
    // Несколько пробелов подряд после «кого» дают пустое или обрамлённое имя.
    let name = name.map(str::trim).filter(|name| !name.is_empty());

    let who = parse_student_ref(who).ok_or(USAGE)?;
    Ok((who, name))
}

/// Разбирает аргумент `/delstudent <@username|id>`.
pub fn parse_del_student(args: &str) -> Result<StudentRef<'_>, &'static str> {
    const USAGE: &str = "Использование: /delstudent @username или /delstudent <id>";
    parse_student_ref(args.trim()).ok_or(USAGE)
}

/// Разбирает аргумент `/addgroup <название>`: название без пробелов по краям.
pub fn parse_add_group(args: &str) -> Result<&str, &'static str> {
    const USAGE: &str = "Использование: /addgroup <название>";
    let name = args.trim();
    if name.is_empty() {
        Err(USAGE)
    } else {
        Ok(name)
    }
}

fn parse_student_ref(who: &str) -> Option<StudentRef<'_>> {
    match who.strip_prefix('@') {
        // В username Telegram бывают только латиница, цифры и «_».
        Some(username)
            if !username.is_empty()
                && username
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
        {
            Some(StudentRef::Username(username))
        }
        Some(_) => None,
        None => who.parse().ok().map(StudentRef::Id),
    }
}

/// Подсказка ученику: где его уроки. Также в ответ на обычное сообщение.
pub(super) const STUDENT_HINT: &str = "Ваши ближайшие уроки и кнопка «Не смогу» — в /my";
/// Подсказка незнакомцу: как попасть к репетитору.
pub(super) const STRANGER_HINT: &str =
    "Чтобы записаться к репетитору, попросите у него ссылку-приглашение";

/// Ответ на `/start` без приглашения: подсказка, с чего начать, по роли.
fn welcome(role: &Role, monday: NaiveDate) -> flow::Screen {
    match role {
        Role::Tutor => flow::Screen::new(
            "Здравствуйте! Записать урок — «➕ Записать», расписание на неделю — «📅 Неделя». \
             Все команды: /help",
            InlineKeyboardMarkup::new([[
                keyboards::button("➕ Записать", Action::AddLesson),
                keyboards::button("📅 Неделя", Action::Week { monday }),
            ]]),
        ),
        Role::Student(student) => flow::Screen::new(
            format!("Здравствуйте, {}! {STUDENT_HINT}", student.name),
            keyboards::none(),
        ),
        Role::Stranger => {
            flow::Screen::new(format!("Здравствуйте! {STRANGER_HINT}"), keyboards::none())
        }
    }
}

pub async fn answer(
    bot: Bot,
    msg: Message,
    cmd: Command,
    config: Arc<Config>,
    db: Db,
) -> ResponseResult<()> {
    // Сохраняем каждого, кто пишет боту. Ошибка базы не должна мешать ответу.
    if let Some(user) = &msg.from {
        let user = User {
            id: user.id.0 as i64,
            username: user.username.clone(),
            name: user.full_name(),
        };
        if let Err(err) = db.upsert_user(&user).await {
            log::warn!("Не удалось сохранить пользователя {}: {err:#}", user.id);
        }
    }

    let is_admin = msg
        .from
        .as_ref()
        .is_some_and(|user| config.is_admin(user.id.0 as i64));
    if cmd.is_tutor_only() && !is_admin {
        bot.send_message(msg.chat.id, "Эта команда только для репетитора")
            .await?;
        return Ok(());
    }

    match cmd {
        // `/start <токен>` приходит, когда человек открыл ссылку-приглашение.
        Command::Start(token) if !token.trim().is_empty() => {
            let text = join(&bot, &config, &db, &msg, token.trim()).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Start(_) => {
            let role = match &msg.from {
                Some(user) => Role::of(&config, &db, user.id.0 as i64)
                    .await
                    .unwrap_or_else(|err| {
                        log::error!("Не удалось найти ученика {}: {err:#}", user.id);
                        Role::Stranger
                    }),
                None => Role::Stranger,
            };
            let screen = welcome(&role, week_start(config.now().date_naive()));
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::Help => {
            let commands = if is_admin {
                Command::bot_commands()
            } else {
                Command::public_commands()
            };
            bot.send_message(msg.chat.id, Command::help_text(&commands))
                .await?;
        }
        Command::My => {
            let screen = my(&config, &db, &msg).await;
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::Week => {
            let monday = week_start(config.now().date_naive());
            let screen = lessons::week_screen(&config, &db, monday)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось получить уроки на неделю: {err:#}");
                    flow::Screen::new("Не удалось получить уроки на неделю", keyboards::none())
                });
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::Add => {
            let screen = flow::students_screen(&db).await.unwrap_or_else(|err| {
                log::error!("Не удалось получить список учеников: {err:#}");
                flow::Screen::new("Не удалось получить список учеников", keyboards::none())
            });
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::AddGroup(args) => {
            let screen = add_group(&config, &db, &args).await;
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::AddStudent(args) => {
            // Команда только для репетитора, так что отправитель и есть репетитор.
            let tutor = msg.from.as_ref().map(|user| user.full_name());
            let text = add_student(&bot, &db, &args, tutor.as_deref().unwrap_or("")).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Students => {
            let text = match db.active_students().await {
                Ok(students) => students_text(&students),
                Err(err) => {
                    log::error!("Не удалось получить список учеников: {err:#}");
                    "Не удалось получить список учеников".to_string()
                }
            };
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::DelStudent(args) => {
            let text = del_student(&db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Users => {
            let text = match db.users().await {
                Ok(users) => users_text(&users),
                Err(err) => {
                    log::error!("Не удалось получить список пользователей: {err:#}");
                    "Не удалось получить список пользователей".to_string()
                }
            };
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Invite(args) => {
            let text = create_invite(&bot, &config, &db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
    }
    Ok(())
}

/// Выполняет /addgroup: находит или создаёт группу и показывает первый экран записи.
async fn add_group(config: &Config, db: &Db, args: &str) -> flow::Screen {
    let name = match parse_add_group(args) {
        Ok(name) => name,
        Err(usage) => return flow::Screen::new(usage, keyboards::none()),
    };
    let group = match db.upsert_group(name).await {
        Ok(group) => group,
        Err(err) => {
            log::error!("Не удалось создать группу {name}: {err:#}");
            return flow::Screen::new("Не удалось создать группу", keyboards::none());
        }
    };
    flow::days_screen(config, db, Who::Group(group.id))
        .await
        .unwrap_or_else(|err| {
            log::error!(
                "Не удалось получить свободное время для группы {}: {err:#}",
                group.id
            );
            flow::Screen::new("Не удалось получить свободное время", keyboards::none())
        })
}

/// Выполняет /my: уроки ученика, репетитору — оставшиеся на сегодня.
async fn my(config: &Config, db: &Db, msg: &Message) -> flow::Screen {
    let failed = || flow::Screen::new("Не удалось получить уроки на сегодня", keyboards::none());
    let Some(user) = &msg.from else {
        return failed();
    };
    let role = match Role::of(config, db, user.id.0 as i64).await {
        Ok(role) => role,
        Err(err) => {
            log::error!("Не удалось найти ученика {}: {err:#}", user.id);
            return failed();
        }
    };
    match role {
        Role::Student(student) => lessons::my_screen(config, db, &student)
            .await
            .unwrap_or_else(|err| {
                log::error!("Не удалось получить уроки ученика {}: {err:#}", student.id);
                failed()
            }),
        Role::Tutor => lessons::today_screen(config, db)
            .await
            .unwrap_or_else(|err| {
                log::error!("Не удалось получить уроки на сегодня: {err:#}");
                failed()
            }),
        Role::Stranger => flow::Screen::new("Вы пока не записаны к репетитору", keyboards::none()),
    }
}

/// Выполняет /addstudent, уведомляет ученика и возвращает текст ответа.
async fn add_student(bot: &Bot, db: &Db, args: &str, tutor: &str) -> String {
    let (who, name) = match parse_add_student(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };

    let user = match find_user(db, &who).await {
        Ok(user) => user,
        Err(text) => return text,
    };

    // Имя не указали: берём то, что пришло из Telegram.
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| user.name.clone());

    let student = match db.add_student(user.id, &name, None).await {
        Ok(student) => student,
        Err(err) => {
            log::error!("Не удалось добавить ученика {}: {err:#}", user.id);
            return "Не удалось добавить ученика".to_string();
        }
    };

    // Ученик уже есть в users, значит писал боту, но мог его заблокировать:
    // ученик при этом всё равно добавлен, просто сообщаем репетитору.
    let notice = format!("Вас добавили к репетитору {tutor}");
    if notify::send(bot, student.user_id, notice).await {
        format!("Ученик добавлен: {}", student.name)
    } else {
        format!(
            "Ученик добавлен: {}, но сообщение ему не доставлено",
            student.name
        )
    }
}

/// Выполняет /invite и возвращает текст ответа со ссылкой.
async fn create_invite(bot: &Bot, config: &Config, db: &Db, args: &str) -> String {
    let (name, note) = match invite::parse_args(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };

    // Имя бота для ссылки берём у Telegram: так ссылка не устареет при переименовании.
    let me = match bot.get_me().await {
        Ok(me) => me,
        Err(err) => {
            log::error!("Не удалось узнать имя бота: {err}");
            return "Не удалось создать приглашение".to_string();
        }
    };

    let now = config.now().with_timezone(&Utc);
    let token = invite::new_token();
    let created = db
        .create_invite(&token, name, note, now, invite::expires_at(now))
        .await;
    match created {
        Ok(created) => format!(
            "Приглашение для ученика «{}» действует до {}. Перешлите ему ссылку:\n{}",
            created.name,
            text::moment(config.local(created.expires_at)),
            invite::link(me.username(), &created.token)
        ),
        Err(err) => {
            log::error!("Не удалось сохранить приглашение: {err:#}");
            "Не удалось создать приглашение".to_string()
        }
    }
}

/// Принимает приглашение из `/start <токен>`, уведомляет репетитора
/// и возвращает текст ответа открывшему ссылку.
async fn join(bot: &Bot, config: &Config, db: &Db, msg: &Message, token: &str) -> String {
    const FAILED: &str = "Не удалось принять приглашение, попробуйте ещё раз позже";
    const ASK_NEW: &str = "Попросите репетитора прислать новую ссылку";

    let Some(user) = &msg.from else {
        return FAILED.to_string();
    };
    let user_id = user.id.0 as i64;

    // Приглашение тратится только на нового человека.
    match Role::of(config, db, user_id).await {
        Ok(Role::Tutor) => {
            return "Это ссылка для ученика: перешлите её ему. \
                    Сами вы по ней в ученики не попадёте"
                .to_string();
        }
        Ok(Role::Student(_)) => return "Вы уже в списке учеников. Ваши уроки: /my".to_string(),
        Ok(Role::Stranger) => {}
        Err(err) => {
            log::error!("Не удалось найти ученика {user_id}: {err:#}");
            return FAILED.to_string();
        }
    }

    let now = config.now().with_timezone(&Utc);
    let student = match db.accept_invite(token, user_id, now).await {
        Ok(Ok(student)) => student,
        Ok(Err(reason)) => {
            let reason = match reason {
                InviteError::NotFound => "Приглашение не найдено.",
                InviteError::Used => "Это приглашение уже использовано.",
                InviteError::Expired => "Срок действия приглашения истёк.",
            };
            return format!("{reason} {ASK_NEW}");
        }
        Err(err) => {
            log::error!("Не удалось принять приглашение для {user_id}: {err:#}");
            return FAILED.to_string();
        }
    };

    let who = match &user.username {
        Some(username) => format!("{} (@{username})", student.name),
        None => student.name.clone(),
    };
    notify::send(
        bot,
        config.id,
        format!("Новый ученик по приглашению: {who}"),
    )
    .await;
    format!(
        "Готово, {}, вы в списке учеников. Здесь будут приходить напоминания \
         об уроках, а ваши уроки всегда можно посмотреть командой /my",
        student.name
    )
}

/// Выполняет /delstudent и возвращает текст ответа.
async fn del_student(db: &Db, args: &str) -> String {
    let who = match parse_del_student(args) {
        Ok(who) => who,
        Err(usage) => return usage.to_string(),
    };
    let user = match find_user(db, &who).await {
        Ok(user) => user,
        Err(text) => return text,
    };
    match db.deactivate_student(user.id).await {
        Ok(true) => format!("Ученик убран: {}", user.name),
        Ok(false) => format!("{} сейчас не в списке учеников", user.name),
        Err(err) => {
            log::error!("Не удалось убрать ученика {}: {err:#}", user.id);
            "Не удалось убрать ученика".to_string()
        }
    }
}

/// Ищет пользователя среди тех, кто писал боту. В `Err` — готовый ответ репетитору.
async fn find_user(db: &Db, who: &StudentRef<'_>) -> Result<User, String> {
    let user = match who {
        StudentRef::Username(username) => db.user_by_username(username).await,
        StudentRef::Id(id) => db.user_by_id(*id).await,
    };
    match user {
        Ok(Some(user)) => Ok(user),
        // Боту нельзя написать первым: Telegram пускает только тех, кто сам открыл чат.
        Ok(None) => {
            let who = match who {
                StudentRef::Username(username) => format!("@{username}"),
                StudentRef::Id(id) => id.to_string(),
            };
            Err(format!(
                "{who} ещё не писал боту. Попросите ученика открыть бота и нажать /start, \
                 потом повторите команду"
            ))
        }
        Err(err) => {
            log::error!("Не удалось найти пользователя: {err:#}");
            Err("Не удалось найти пользователя".to_string())
        }
    }
}

fn students_text(students: &[Student]) -> String {
    if students.is_empty() {
        return "Учеников пока нет".to_string();
    }
    students
        .iter()
        .map(|student| match &student.note {
            Some(note) => format!("{} — {} ({note})", student.name, student.user_id),
            None => format!("{} — {}", student.name, student.user_id),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn users_text(users: &[User]) -> String {
    if users.is_empty() {
        return "Пока никто не писал боту".to_string();
    }
    users
        .iter()
        .map(|user| match &user.username {
            Some(username) => format!("{} (@{username}) — {}", user.name, user.id),
            None => format!("{} — {}", user.name, user.id),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use teloxide::types::InlineKeyboardButtonKind;

    fn buttons(screen: &flow::Screen) -> Vec<(String, String)> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(d) => (b.text.clone(), d.clone()),
                other => panic!("unexpected button kind {other:?}"),
            })
            .collect()
    }

    #[test]
    fn welcome_by_role() {
        let monday = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();

        let tutor = welcome(&Role::Tutor, monday);
        assert_eq!(
            tutor.text,
            "Здравствуйте! Записать урок — «➕ Записать», расписание на неделю — «📅 Неделя». Все команды: /help"
        );
        assert_eq!(tutor.keyboard.inline_keyboard.len(), 1);
        assert_eq!(
            buttons(&tutor),
            [
                ("➕ Записать".to_string(), "ad".to_string()),
                ("📅 Неделя".to_string(), "wk:20261102".to_string())
            ]
        );

        let student = welcome(
            &Role::Student(Student {
                id: 1,
                user_id: 1001,
                name: "Иван".to_string(),
                note: None,
                active: true,
            }),
            monday,
        );
        assert_eq!(
            student.text,
            "Здравствуйте, Иван! Ваши ближайшие уроки и кнопка «Не смогу» — в /my"
        );
        assert!(buttons(&student).is_empty());

        let stranger = welcome(&Role::Stranger, monday);
        assert_eq!(
            stranger.text,
            "Здравствуйте! Чтобы записаться к репетитору, попросите у него ссылку-приглашение"
        );
        assert!(buttons(&stranger).is_empty());
    }

    #[test]
    fn parse_add_student_args() {
        assert_eq!(
            parse_add_student("  @ivan  "),
            Ok((StudentRef::Username("ivan"), None))
        );
        assert_eq!(
            parse_add_student("@ivan   Иван Петров "),
            Ok((StudentRef::Username("ivan"), Some("Иван Петров")))
        );
        assert_eq!(
            parse_add_student("123456 Мария"),
            Ok((StudentRef::Id(123456), Some("Мария")))
        );
        assert!(parse_add_student("").is_err());
        assert!(parse_add_student("@").is_err());
        assert!(parse_add_student("ivan").is_err());
    }

    #[test]
    fn parse_del_student_args() {
        assert_eq!(
            parse_del_student(" @ivan "),
            Ok(StudentRef::Username("ivan"))
        );
        assert_eq!(parse_del_student("42"), Ok(StudentRef::Id(42)));
        assert!(parse_del_student("").is_err());
        assert!(parse_del_student("@ivan Иван").is_err());
    }

    #[test]
    fn parse_add_group_args() {
        assert_eq!(parse_add_group("  Python  "), Ok("Python"));
        assert_eq!(parse_add_group("Английский B1"), Ok("Английский B1"));
        assert!(parse_add_group("").is_err());
        assert!(parse_add_group("   ").is_err());
    }

    #[test]
    fn public_commands_hide_tutor_only() {
        let names: Vec<_> = Command::public_commands()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert_eq!(names, ["/start", "/help", "/my"]);
    }
}
