use super::context::AppContext;
use super::role::Role;
use super::{flow, homework, keyboards, lessons};
use crate::callback::Action;
use crate::config::Config;
use crate::db::{Db, TelegramLinkError};
use crate::invite::{self, InviteError};
use crate::models::{InviteKind, Parent, Student, User, Who};
use crate::notify;
use crate::schedule::week_start;
use crate::service::people::{self, StudentRef, parse_student_ref};
use crate::web::auth::STRANGER;
use crate::web_login;
use chrono::{NaiveDate, Utc};
use teloxide::{
    prelude::*,
    types::{BotCommand, InlineKeyboardButton, InlineKeyboardMarkup, WebAppInfo},
    utils::command::BotCommands,
};
use url::Url;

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
    /// Мои уроки и ДЗ: ученику ближайшие, репетитору на сегодня
    My,
    /// ДЗ: кто сдал, кто нет
    Homework,
    /// Добавить ученика: @username или id, опционально добавить имя
    AddStudent(String),
    /// Показать всех учеников
    Students,
    /// Удалить ученика: @username или id
    DelStudent(String),
    /// Ученики и родители кабинета
    Users,
    /// Ссылка приглашение для ученика: имя, комментарий
    Invite(String),
    /// Добавить ученика без Telegram: имя, телефон, заметка
    InvitePhone(String),
    /// Список детей родителя
    Children,
    /// Ссылка-приглашение для родителя: имя, заметка
    InviteParent(String),
    /// Добавить родителя без Telegram: имя, телефон, заметка
    ParentPhone(String),
    /// Показать всех родителей
    Parents,
    /// Удалить родителя: @username или id
    DelParent(String),
}

impl Command {
    /// Единственное место, где перечислены команды репетитора.
    pub fn is_tutor_only(&self) -> bool {
        matches!(
            self,
            Command::Add
                | Command::AddGroup(_)
                | Command::Week
                | Command::Homework
                | Command::AddStudent(_)
                | Command::Students
                | Command::DelStudent(_)
                | Command::Users
                | Command::Invite(_)
                | Command::InvitePhone(_)
                | Command::InviteParent(_)
                | Command::ParentPhone(_)
                | Command::Parents
                | Command::DelParent(_)
        )
    }

    /// Команды, чей ответ содержит данные кабинета: в группе их увидят посторонние.
    /// `/my` и `/children` открывают личные данные для любой роли, поэтому им нужен
    /// личный чат; `/start` в группе отвечает отдельной безопасной подсказкой.
    pub fn needs_private_chat(&self, _role: &Role) -> bool {
        self.is_tutor_only() || matches!(self, Command::My | Command::Children)
    }

    /// Команды, доступные всем: всё, кроме команд репетитора.
    pub fn public_commands() -> Vec<BotCommand> {
        Command::bot_commands()
            .into_iter()
            .filter(|c| Command::parse(&c.command, "").is_ok_and(|cmd| !cmd.is_tutor_only()))
            .collect()
    }

    /// Команды родителя: только /help и /children.
    pub fn parent_commands() -> Vec<BotCommand> {
        Command::public_commands()
            .into_iter()
            .filter(|c| matches!(c.command.as_str(), "/help" | "/children"))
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

/// Разбирает аргументы `/invitephone <имя>, <телефон>[, заметка]`. Первая запятая
/// отделяет имя, вторая — телефон; остаток — заметка (может содержать запятые).
pub fn parse_invite_phone(args: &str) -> Result<(&str, &str, Option<&str>), &'static str> {
    const USAGE: &str = "Использование: /invitephone <имя>, <телефон>[, заметка], например /invitephone Маша, +7 999 123-45-67, 9 класс";

    let (name, rest) = args.split_once(',').ok_or(USAGE)?;
    let (phone, note) = match rest.split_once(',') {
        Some((phone, note)) => (phone, Some(note)),
        None => (rest, None),
    };
    let name = name.trim();
    let phone = phone.trim();
    if name.is_empty() || phone.is_empty() {
        return Err(USAGE);
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    Ok((name, phone, note))
}

/// Разбирает аргументы `/inviteparent <имя>[, заметка]` (как /invite).
pub fn parse_invite_parent(args: &str) -> Result<(&str, Option<&str>), &'static str> {
    const USAGE: &str = "Использование: /inviteparent <имя>[, заметка], например /inviteparent Ольга, мама Маши";

    let (name, note) = match args.split_once(',') {
        Some((name, note)) => (name, Some(note)),
        None => (args, None),
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(USAGE);
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    Ok((name, note))
}

/// Разбирает аргументы `/parentphone <имя>, <телефон>[, заметка]` (как /invitephone).
pub fn parse_parent_phone(args: &str) -> Result<(&str, &str, Option<&str>), &'static str> {
    const USAGE: &str = "Использование: /parentphone <имя>, <телефон>[, заметка], например /parentphone Ольга, +7 999 123-45-67, мама Маши";

    let (name, rest) = args.split_once(',').ok_or(USAGE)?;
    let (phone, note) = match rest.split_once(',') {
        Some((phone, note)) => (phone, Some(note)),
        None => (rest, None),
    };
    let name = name.trim();
    let phone = phone.trim();
    if name.is_empty() || phone.is_empty() {
        return Err(USAGE);
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    Ok((name, phone, note))
}

/// Разбирает аргумент `/delstudent <@username|id>`.
pub fn parse_del_student(args: &str) -> Result<StudentRef<'_>, &'static str> {
    const USAGE: &str = "Использование: /delstudent @username или /delstudent <id>";
    parse_student_ref(args.trim()).ok_or(USAGE)
}

/// Разбирает аргумент `/delparent <@username|id>`.
pub fn parse_del_parent(args: &str) -> Result<StudentRef<'_>, &'static str> {
    const USAGE: &str = "Использование: /delparent @username или /delparent <id>";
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

/// Подсказка ученику: где его уроки. Также в ответ на обычное сообщение.
pub(super) const STUDENT_HINT: &str = "Ваши ближайшие уроки и кнопка «Не смогу» — в /my";
/// Подсказка незнакомцу: как попасть к репетитору.
pub(super) const STRANGER_HINT: &str =
    "Чтобы записаться к репетитору, попросите у него ссылку-приглашение";
/// Подсказка родителю: где смотреть данные детей.
pub(super) const PARENT_HINT: &str = "Дети: /children";
/// Подсказка не-родителю на /children.
pub(super) const CHILDREN_HINT: &str = "Это команда для родителей: список их детей";

/// Кнопка, открывающая веб-приложение.
const OPEN_WEBAPP: &str = "Открыть приложение";
/// Ответ на команду с данными кабинета в группе: их увидели бы посторонние.
const PRIVATE_CHAT: &str = "Эта команда работает только в личном чате с ботом";
/// Приветствие `/start` в группе: без роли, имени и кнопок кабинета.
const GROUP_START: &str = "Здравствуйте! Команды и кнопки бота работают в личном чате с ботом";
/// Ответ на `/start weblogin` в группе: ссылка входа — учётные данные.
const WEB_LOGIN_PRIVATE: &str = "Ссылку для входа можно получить только в личном чате с ботом";

/// Добавляет под экраном кнопку веб-приложения, если оно включено и уместно.
pub(super) fn with_webapp(mut screen: flow::Screen, url: Option<&Url>) -> flow::Screen {
    if let Some(url) = url {
        screen.keyboard = screen.keyboard.append_row([InlineKeyboardButton::web_app(
            OPEN_WEBAPP,
            WebAppInfo { url: url.clone() },
        )]);
    }
    screen
}

/// Ответ на `/start` без приглашения: подсказка, с чего начать, по роли.
pub(super) fn welcome(role: &Role, monday: NaiveDate) -> flow::Screen {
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
        Role::Parent(parent) => flow::Screen::new(
            format!("Здравствуйте, {}! {PARENT_HINT}", parent.name),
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
    ctx: AppContext,
) -> ResponseResult<()> {
    // Сохраняем каждого, кто пишет боту. Ошибка базы не должна мешать ответу.
    if let Some(user) = &msg.from {
        let user = User {
            id: user.id.0 as i64,
            username: user.username.clone(),
            name: user.full_name(),
        };
        if let Err(err) = ctx.db.upsert_user(&user).await {
            log::warn!("Не удалось сохранить пользователя {}: {err:#}", user.id);
        }
    }

    let current = match ctx.resolve(msg.from.as_ref()).await {
        Ok(current) => current,
        Err(err) => {
            let user_id = msg.from.as_ref().map(|user| user.id.0).unwrap_or_default();
            log::error!("Не удалось определить кабинет {user_id}: {err:#}");
            bot.send_message(msg.chat.id, "Что-то пошло не так, попробуйте ещё раз").await?;
            return Ok(());
        }
    };
    let config = current.config;
    let db = current.db;
    let role = current.role;

    // Учётные данные и данные кабинета не отвечаем в группу: там их прочитают
    // посторонние. В группе работают только /start и /help.
    if !msg.chat.is_private() && cmd.needs_private_chat(&role) {
        bot.send_message(msg.chat.id, PRIVATE_CHAT).await?;
        return Ok(());
    }

    let is_tutor = matches!(role, Role::Tutor);
    if cmd.is_tutor_only() && !is_tutor {
        bot.send_message(msg.chat.id, "Эта команда только для репетитора")
            .await?;
        return Ok(());
    }

    match cmd {
        // В группе `/start` с любым payload (приглашение, `weblogin`, `link_`)
        // не разбираем: принятие добавило бы участника, ответ назвал бы его имя,
        // а ссылка входа и привязка — учётные данные. Токен остаётся нетронутым.
        Command::Start(_) if !msg.chat.is_private() => {
            bot.send_message(msg.chat.id, GROUP_START).await?;
        }
        // `/start <токен>` приходит, когда человек открыл ссылку-приглашение
        // или нажал «Войти через бота» на экране входа (`weblogin`).
        Command::Start(token) if !token.trim().is_empty() => {
            let token = token.trim();
            let text = if token == "weblogin" {
                match web_login_reply(&config, &db, &msg).await {
                    Some(text) => text,
                    // SITE_URL не задан: вход по ссылке выключен, это неизвестное приглашение.
                    None => join(&bot, &ctx, role, &msg, token).await,
                }
            } else if let Some(link_token) = token.strip_prefix("link_") {
                telegram_link_reply(&bot, &config, &db, &msg, link_token).await
            } else {
                join(&bot, &ctx, role, &msg, token).await
            };
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Start(_) => {
            // Кнопка приложения — только в личке и только тем, кому есть что в нём открыть.
            let webapp = config
                .webapp_url
                .as_ref()
                .filter(|_| msg.chat.is_private() && !matches!(role, Role::Stranger));
            // Регистрация кабинета: только открытый флаг, личка и свободный id.
            // `can_register` решает показ; право проверяет `register_tutor` заново.
            let signup = ctx.registration_open
                && msg.chat.is_private()
                && matches!(role, Role::Stranger)
                && match msg.from.as_ref() {
                    Some(user) => ctx
                        .db
                        .can_register(user.id.0 as i64)
                        .await
                        .unwrap_or_else(|err| {
                            log::error!("Не удалось проверить регистрацию: {err:#}");
                            false
                        }),
                    None => false,
                };
            let screen = if signup {
                super::registration::signup_welcome(&config)
            } else {
                with_webapp(
                    welcome(&role, week_start(config.now().date_naive())),
                    webapp,
                )
            };
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::Help => {
            let commands = help_commands(&role);
            bot.send_message(msg.chat.id, Command::help_text(&commands))
                .await?;
        }
        Command::My => {
            let screen = my(&config, &db, &role, &msg).await;
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::Homework => {
            let screen = homework::overview_screen(&config, &db)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось получить обзор ДЗ: {err:#}");
                    flow::Screen::new("Не удалось получить обзор ДЗ", keyboards::none())
                });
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
            let text = match db.people().await {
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
        Command::InvitePhone(args) => {
            let text = invite_phone(&config, &db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Children => {
            let screen = children(&config, &db, &role, &msg).await;
            bot.send_message(msg.chat.id, screen.text)
                .reply_markup(screen.keyboard)
                .await?;
        }
        Command::InviteParent(args) => {
            let text = invite_parent(&bot, &config, &db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::ParentPhone(args) => {
            let text = parent_phone(&config, &db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::Parents => {
            let text = parents_list(&db).await;
            bot.send_message(msg.chat.id, text).await?;
        }
        Command::DelParent(args) => {
            let text = del_parent(&db, &args).await;
            bot.send_message(msg.chat.id, text).await?;
        }
    }
    Ok(())
}

/// Команды /help по уже решённой роли: посторонний и ученик видят публичный
/// набор, родитель — родительский, репетитор — полный. Отдельного чтения роли
/// и базы здесь нет.
fn help_commands(role: &Role) -> Vec<BotCommand> {
    match role {
        Role::Tutor => Command::bot_commands(),
        Role::Parent(_) => Command::parent_commands(),
        Role::Student(_) | Role::Stranger => Command::public_commands(),
    }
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
/// Роль уже решена кабинетом: посторонний не читает сегодняшние уроки кабинета.
async fn my(config: &Config, db: &Db, role: &Role, msg: &Message) -> flow::Screen {
    let failed = || flow::Screen::new("Не удалось получить уроки на сегодня", keyboards::none());
    let webapp = config.webapp_url.as_ref().filter(|_| msg.chat.is_private());
    match role {
        Role::Student(student) => lessons::my_screen(config, db, student)
            .await
            .map(|screen| with_webapp(screen, webapp))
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
        Role::Parent(_) => with_webapp(flow::Screen::new(PARENT_HINT, keyboards::none()), webapp),
        Role::Stranger => flow::Screen::new("Вы пока не записаны к репетитору", keyboards::none()),
    }
}

/// Выполняет /children: родителю список его детей, остальным подсказка.
/// Как и /my, роль уже решена кабинетом; посторонний ничего не читает.
async fn children(config: &Config, db: &Db, role: &Role, msg: &Message) -> flow::Screen {
    let failed = || flow::Screen::new("Не удалось получить список детей", keyboards::none());
    let webapp = config.webapp_url.as_ref().filter(|_| msg.chat.is_private());
    let Role::Parent(parent) = role else {
        return flow::Screen::new(CHILDREN_HINT, keyboards::none());
    };
    match db.children_of_parent(parent.id).await {
        Ok(children) => with_webapp(
            flow::Screen::new(children_text(&children), keyboards::none()),
            webapp,
        ),
        Err(err) => {
            log::error!("Не удалось получить детей родителя {}: {err:#}", parent.id);
            failed()
        }
    }
}

fn children_text(children: &[Student]) -> String {
    if children.is_empty() {
        return "Пока нет привязанных учеников. Попросите репетитора привязать детей".to_string();
    }
    let names = children
        .iter()
        .map(|s| s.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("Ваши дети: {names}. Занятия, ДЗ и тесты — в приложении")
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

    match people::add_user(bot, db, &user, name, tutor).await {
        Ok(added) => added.done_text(),
        Err(err) => {
            log::error!("Не удалось добавить ученика {}: {err:#}", user.id);
            "Не удалось добавить ученика".to_string()
        }
    }
}

/// Выполняет /invite и возвращает текст ответа со ссылкой.
async fn create_invite(bot: &Bot, config: &Config, db: &Db, args: &str) -> String {
    let (name, note) = match invite::parse_args(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };

    match people::create_invite(bot, config, db, name, note).await {
        Ok(Ok(invite)) => invite.done_text(),
        // parse_args уже отказал на пустое имя.
        Ok(Err(refusal)) => refusal.text(),
        Err(err) => {
            log::error!("{err:#}");
            "Не удалось создать приглашение".to_string()
        }
    }
}

/// Выполняет /inviteparent и возвращает текст ответа со ссылкой.
async fn invite_parent(bot: &Bot, config: &Config, db: &Db, args: &str) -> String {
    let (name, note) = match parse_invite_parent(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };

    match people::create_parent_invite(bot, config, db, name, note).await {
        Ok(Ok(invite)) => invite.done_text(),
        Ok(Err(refusal)) => refusal.text(),
        Err(err) => {
            log::error!("{err:#}");
            "Не удалось создать приглашение".to_string()
        }
    }
}

/// Выполняет /invitephone и возвращает текст ответа с логином и паролем.
async fn invite_phone(config: &Config, db: &Db, args: &str) -> String {
    let (name, phone, note) = match parse_invite_phone(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };
    match people::create_web_student(db, name, phone, note).await {
        Ok(Ok(web)) => {
            let address = config
                .site_url
                .as_ref()
                .or(config.webapp_url.as_ref())
                .map(|url| url.as_str().trim_end_matches('/'));
            let mut lines = vec![format!("Ученик без Telegram добавлен: {}", web.student.name)];
            if let Some(address) = address {
                lines.push(format!("Вход в браузере: {address}"));
            }
            lines.push(format!("Логин: {}", web.login));
            lines.push(format!("Пароль: {}", web.password));
            lines.push("Пароль показывается один раз — передайте его ученику.".to_string());
            lines.join("\n")
        }
        Ok(Err(refusal)) => refusal.text(),
        Err(err) => {
            log::error!("Не удалось добавить ученика {name}: {err:#}");
            "Не удалось добавить ученика".to_string()
        }
    }
}

/// Выполняет /parentphone и возвращает текст ответа с логином и паролем.
/// Заметка показывается последней строкой, но не хранится: в `parents` нет колонки note.
async fn parent_phone(config: &Config, db: &Db, args: &str) -> String {
    let (name, phone, note) = match parse_parent_phone(args) {
        Ok(parsed) => parsed,
        Err(usage) => return usage.to_string(),
    };
    match people::create_web_parent(db, name, phone).await {
        Ok(Ok(web)) => {
            let address = config
                .site_url
                .as_ref()
                .or(config.webapp_url.as_ref())
                .map(|url| url.as_str().trim_end_matches('/'));
            let mut lines = vec![format!("Родитель без Telegram добавлен: {}", web.parent.name)];
            if let Some(address) = address {
                lines.push(format!("Вход в браузере: {address}"));
            }
            lines.push(format!("Логин: {}", web.login));
            lines.push(format!("Пароль: {}", web.password));
            lines.push("Пароль показывается один раз — передайте его родителю.".to_string());
            if let Some(note) = note {
                lines.push(format!("Заметка: {note}"));
            }
            lines.join("\n")
        }
        Ok(Err(refusal)) => refusal.text(),
        Err(err) => {
            log::error!("Не удалось добавить родителя {name}: {err:#}");
            "Не удалось добавить родителя".to_string()
        }
    }
}

/// Текст отказа приглашения: причина и просьба прислать новую ссылку.
fn invite_refusal(reason: InviteError, ask_new: &str) -> String {
    let reason = match reason {
        InviteError::NotFound => "Приглашение не найдено.",
        InviteError::Used => "Это приглашение уже использовано.",
        InviteError::Expired => "Срок действия приглашения истёк.",
        // Активному участнику ссылка не нужна: новую просить не надо.
        InviteError::AlreadyStudent => {
            return "Вы уже в списке учеников. Ваши уроки: /my".to_string();
        }
        InviteError::AlreadyParent => {
            return format!("Вы уже в списке родителей. {PARENT_HINT}");
        }
    };
    format!("{reason} {ask_new}")
}

/// Текст тому, кто сам репетитор этого кабинета: ссылка не для него.
fn invite_for_other(kind: InviteKind) -> String {
    match kind {
        InviteKind::Student => "Это ссылка для ученика: перешлите её ему. \
            Сами вы по ней в ученики не попадёте"
            .to_string(),
        InviteKind::Parent => "Это ссылка для родителя: перешлите её ему. \
            Сами вы по ней в родители не попадёте"
            .to_string(),
    }
}

/// Принимает приглашение из `/start <токен>`, уведомляет репетитора
/// и возвращает текст ответа открывшему ссылку.
async fn join(bot: &Bot, ctx: &AppContext, sender: Role, msg: &Message, token: &str) -> String {
    const FAILED: &str = "Не удалось принять приглашение, попробуйте ещё раз позже";
    const ASK_NEW: &str = "Попросите репетитора прислать новую ссылку";

    let Some(user) = &msg.from else {
        return FAILED.to_string();
    };
    let user_id = user.id.0 as i64;

    // Кабинет выбирает строка приглашения, а не отправитель: ссылку мог прислать
    // репетитор другого кабинета. Токен ищем без кабинета: он и есть вход.
    let scope = match ctx.db.invite_scope(token).await {
        Ok(scope) => scope,
        Err(err) => {
            log::error!("Не удалось найти приглашение для {user_id}: {err:#}");
            return FAILED.to_string();
        }
    };
    // Такого приглашения нет (или его кабинет не обслуживается): принять нельзя,
    // а текст, как и раньше, зависит от роли отправителя.
    let Some((kind, owner, _)) = scope else {
        return match sender {
            Role::Tutor => invite_for_other(InviteKind::Student),
            Role::Student(_) => "Вы уже в списке учеников. Ваши уроки: /my".to_string(),
            Role::Parent(_) => format!("Вы уже в списке родителей. {PARENT_HINT}"),
            Role::Stranger => invite_refusal(InviteError::NotFound, ASK_NEW),
        };
    };
    // Конфиг, база и роль принявшего — в кабинете приглашения.
    let current = match ctx.for_tutor(owner, user_id).await {
        Ok(current) => current,
        Err(err) => {
            log::error!("Не удалось открыть кабинет {owner}: {err:#}");
            return FAILED.to_string();
        }
    };
    let config = current.config;
    let db = current.db;
    // Свой репетитор получает отказ; приглашение не тратится. Уже добавленный
    // участник и повтор тем же пользователем решаются в транзакции принятия,
    // поэтому устаревшая роль этого чтения не может отказать повтору.
    if matches!(current.role, Role::Tutor) {
        return invite_for_other(kind);
    }

    let now = config.now().with_timezone(&Utc);
    let text = match kind {
        InviteKind::Parent => {
            let accepted = match db.accept_parent_invite(token, user_id, now).await {
                Ok(Ok(accepted)) => accepted,
                Ok(Err(reason)) => return invite_refusal(reason, ASK_NEW),
                Err(err) => {
                    log::error!("Не удалось принять приглашение для {user_id}: {err:#}");
                    return FAILED.to_string();
                }
            };
            let replay = accepted.replay;
            let parent = accepted.value;
            let who = match &user.username {
                Some(username) => format!("{} (@{username})", parent.name),
                None => parent.name.clone(),
            };
            // Повтор своей ссылки не шлёт репетитору второе «новый родитель».
            if !replay {
                notify::send(
                    bot,
                    config.id,
                    format!("Новый родитель по приглашению: {who}"),
                )
                .await;
            }
            format!(
                "Готово, {}, вы в списке родителей. Здесь будут приходить уведомления о детях, \
                 а их занятия всегда можно посмотреть командой /children",
                parent.name
            )
        }
        InviteKind::Student => {
            let accepted = match db.accept_invite(token, user_id, now).await {
                Ok(Ok(accepted)) => accepted,
                Ok(Err(reason)) => return invite_refusal(reason, ASK_NEW),
                Err(err) => {
                    log::error!("Не удалось принять приглашение для {user_id}: {err:#}");
                    return FAILED.to_string();
                }
            };
            let replay = accepted.replay;
            let student = accepted.value;
            let who = match &user.username {
                Some(username) => format!("{} (@{username})", student.name),
                None => student.name.clone(),
            };
            // Повтор своей ссылки не шлёт репетитору второе «новый ученик».
            if !replay {
                notify::send(bot, config.id, format!("Новый ученик по приглашению: {who}")).await;
            }
            format!(
                "Готово, {}, вы в списке учеников. Здесь будут приходить напоминания \
                 об уроках, а ваши уроки всегда можно посмотреть командой /my",
                student.name
            )
        }
    };
    // Членство, выбранный кабинет и признак «первый раз или повтор» записаны
    // одной транзакцией принятия (`Db::accept_invite`/`accept_parent_invite`):
    // ответ и уведомление выше идут только от её результата, а повтор той же
    // ссылки выберет кабинет снова.
    text
}

/// `/start weblogin`: одноразовая ссылка для входа в браузере.
/// `None` — только «SITE_URL не задан» (тогда обработчик зовёт `join`).
async fn web_login_reply(config: &Config, db: &Db, msg: &Message) -> Option<String> {
    const FAILED: &str = "Не удалось создать ссылку для входа, попробуйте ещё раз позже";
    let site_url = config.site_url.as_ref()?;
    // Ссылка входа — учётные данные: в группе её прочитали бы посторонние,
    // поэтому токен даже не создаём.
    if !msg.chat.is_private() {
        return Some(WEB_LOGIN_PRIVATE.to_string());
    }
    let Some(user) = &msg.from else {
        return Some(FAILED.to_string());
    };
    let user_id = user.id.0 as i64;
    // Без кабинета ссылку не выдаём: обменять её будет не на что.
    if db.tenant().is_err() {
        return Some(STRANGER.to_string());
    }
    let now = config.now().with_timezone(&Utc);
    let token = invite::new_token();
    if let Err(err) = db
        .create_web_login(&token, user_id, now, web_login::expires_at(now))
        .await
    {
        log::error!("Не удалось создать ссылку для входа для {user_id}: {err:#}");
        return Some(FAILED.to_string());
    }
    Some(format!(
        "Ссылка для входа в браузере:\n{}\nОна действует 10 минут и только один раз.",
        web_login::link(site_url, &token)
    ))
}

/// `/start link_<токен>`: привязка web-аккаунта к Telegram одной транзакцией.
///
/// Токен помечается использованным до уведомлений (mark-before-send). Привязка
/// доступна только постороннему без строк ученика/родителя: даже неактивная строка
/// в любом кабинете блокирует слияние. Уведомление уходит владельцу строки, а не
/// базовому кабинету: web-аккаунт мог быть создан другим репетитором.
async fn telegram_link_reply(
    bot: &Bot,
    config: &Config,
    db: &Db,
    msg: &Message,
    token: &str,
) -> String {
    const LINK_FAILED: &str = "Не удалось привязать Telegram, попробуйте ещё раз позже";
    const LINK_ALREADY_USED: &str = "Этот Telegram уже используется в боте. Привязка доступна только аккаунтам без Telegram.";
    const LINK_ALREADY_LISTED: &str = "Этот Telegram уже был в списках учеников или родителей. Попросите репетитора восстановить запись: привязка не объединяет аккаунты.";
    const LINK_SHARED: &str = "Аккаунт есть в нескольких кабинетах: привязка к Telegram недоступна. Обратитесь к репетитору.";

    let Some(user) = &msg.from else {
        return LINK_FAILED.to_string();
    };
    let user_id = user.id.0 as i64;

    if config.is_admin(user_id) {
        return LINK_ALREADY_USED.to_string();
    }
    // Единственное глобальное чтение людей: строка может лежать в любом кабинете,
    // а роль здесь решает только её наличие и активность.
    let records = match db.identity_records(user_id).await {
        Ok(records) => records,
        Err(err) => {
            log::error!("Не удалось найти пользователя {user_id}: {err:#}");
            return LINK_FAILED.to_string();
        }
    };
    let active = records.student.as_ref().is_some_and(|student| student.active)
        || records.parent.as_ref().is_some_and(|parent| parent.active);
    if active {
        return LINK_ALREADY_USED.to_string();
    }
    if records.student.is_some() || records.parent.is_some() {
        return LINK_ALREADY_LISTED.to_string();
    }

    let now = config.now().with_timezone(&Utc);
    let tg = User {
        id: user_id,
        username: user.username.clone(),
        name: user.full_name(),
    };
    match db.accept_telegram_link(token, &tg, now).await {
        Ok(Ok(())) => {}
        Ok(Err(TelegramLinkError::NotFound)) => {
            return "Ссылка не найдена. Создайте новую в приложении.".to_string();
        }
        Ok(Err(TelegramLinkError::Used)) => {
            return "Ссылка уже использована. Создайте новую в приложении.".to_string();
        }
        Ok(Err(TelegramLinkError::Expired)) => {
            return "Срок действия ссылки истёк. Создайте новую в приложении.".to_string();
        }
        // Гонка: пока шла проверка, этот Telegram id успели записать.
        Ok(Err(TelegramLinkError::AlreadyRegistered)) => {
            return LINK_ALREADY_LISTED.to_string();
        }
        // Ссылка выдана в одном кабинете, а аккаунт уже состоит в нескольких:
        // глобальное слияние перенесло бы членство другого кабинета.
        Ok(Err(TelegramLinkError::Shared)) => {
            return LINK_SHARED.to_string();
        }
        Err(err) => {
            log::error!("Не удалось принять ссылку привязки для {user_id}: {err:#}");
            return LINK_FAILED.to_string();
        }
    }

    // Токен уже использован: ответ и уведомление отправляются после фиксации.
    let records = match db.identity_records(user_id).await {
        Ok(records) => records,
        Err(err) => {
            log::error!("Не удалось найти роль после привязки {user_id}: {err:#}");
            return "Готово! Аккаунт привязан к Telegram.".to_string();
        }
    };
    // Уведомление — владельцу строки действующей роли: активный родитель важнее
    // неактивного ученика. Без владельца адресат не угадывается, поэтому в базе
    // с кабинетами уведомление не уходит; базовый кабинет остаётся запасным
    // только для базы без кабинетов (тесты и прежние записи).
    let owner = match records.owner {
        Some(owner) => Some(owner),
        None if records.tutors == 0 => Some(config.id),
        None => None,
    };
    match Role::from_records(config, user_id, records.student, records.parent) {
        Role::Student(student) => {
            if let Some(owner) = owner {
                notify::send(
                    bot,
                    owner,
                    format!("Ученик {} привязал Telegram к web-аккаунту", student.name),
                )
                .await;
            }
            format!(
                "Готово, {}! Аккаунт привязан к Telegram. Ваши уроки: /my",
                student.name
            )
        }
        Role::Parent(parent) => {
            if let Some(owner) = owner {
                notify::send(
                    bot,
                    owner,
                    format!("Родитель {} привязал Telegram к web-аккаунту", parent.name),
                )
                .await;
            }
            format!(
                "Готово, {}! Аккаунт привязан к Telegram. Дети: /children",
                parent.name
            )
        }
        Role::Tutor | Role::Stranger => {
            log::warn!("После привязки у {user_id} не нашлась роль ученика или родителя");
            "Готово! Аккаунт привязан к Telegram.".to_string()
        }
    }
}

/// Выполняет /delstudent и возвращает текст ответа.
async fn del_student(db: &Db, args: &str) -> String {
    let who = match parse_del_student(args) {
        Ok(who) => who,
        Err(usage) => return usage.to_string(),
    };
    // Удаление идёт по записи кабинета: синтетический web-id разрешён, а чужой
    // аккаунт неотличим от несуществующего — его имя не утекает.
    let student = match people::student_for_removal(db, &who).await {
        Ok(Some(student)) => student,
        Ok(None) => return people::STUDENT_GONE.to_string(),
        Err(err) => {
            log::error!("Не удалось найти ученика {who}: {err:#}");
            return "Не удалось найти ученика".to_string();
        }
    };
    if !student.active {
        return format!("{} сейчас не в списке учеников", student.name);
    }
    match db.deactivate_student(student.user_id).await {
        Ok(true) => format!("Ученик убран: {}", student.name),
        Ok(false) => format!("{} сейчас не в списке учеников", student.name),
        Err(err) => {
            log::error!("Не удалось убрать ученика {}: {err:#}", student.user_id);
            "Не удалось убрать ученика".to_string()
        }
    }
}

/// Выполняет /delparent и возвращает текст ответа. Ищет по записи кабинета.
async fn del_parent(db: &Db, args: &str) -> String {
    let who = match parse_del_parent(args) {
        Ok(who) => who,
        Err(usage) => return usage.to_string(),
    };
    let parent = match people::parent_for_removal(db, &who).await {
        Ok(Some(parent)) => parent,
        Ok(None) => return people::PARENT_GONE.to_string(),
        Err(err) => {
            log::error!("Не удалось найти родителя {who}: {err:#}");
            return "Не удалось найти родителя".to_string();
        }
    };
    if !parent.active {
        return format!("{} сейчас не в списке родителей", parent.name);
    }
    match db.deactivate_parent(parent.user_id).await {
        Ok(true) => format!("Родитель убран: {}", parent.name),
        Ok(false) => format!("{} сейчас не в списке родителей", parent.name),
        Err(err) => {
            log::error!("Не удалось убрать родителя {}: {err:#}", parent.user_id);
            "Не удалось убрать родителя".to_string()
        }
    }
}

/// Ищет пользователя среди тех, кто писал боту. В `Err` — готовый ответ репетитору.
async fn find_user(db: &Db, who: &StudentRef<'_>) -> Result<User, String> {
    match people::find_user(db, who).await {
        Ok(Ok(user)) => Ok(user),
        Ok(Err(refusal)) => Err(refusal.text()),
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

/// Выполняет /parents: активные родители с детьми и логинами, по имени.
async fn parents_list(db: &Db) -> String {
    let parents = match db.active_parents().await {
        Ok(parents) => parents,
        Err(err) => {
            log::error!("Не удалось получить список родителей: {err:#}");
            return "Не удалось получить список родителей".to_string();
        }
    };
    if parents.is_empty() {
        return "Родителей пока нет".to_string();
    }
    let mut lines = Vec::new();
    for parent in &parents {
        let children = match db.children_of_parent(parent.id).await {
            Ok(children) => children.into_iter().map(|s| s.name).collect::<Vec<_>>(),
            Err(err) => {
                log::error!("Не удалось получить детей родителя {}: {err:#}", parent.id);
                Vec::new()
            }
        };
        let login = match db.login_for_tutor(parent.user_id).await {
            Ok(login) => login,
            Err(err) => {
                log::error!("Не удалось получить вход родителя {}: {err:#}", parent.id);
                None
            }
        };
        lines.push(parent_line(parent, &children, login.as_deref()));
    }
    lines.join("\n")
}

fn parent_line(parent: &Parent, children: &[String], login: Option<&str>) -> String {
    let kids = if children.is_empty() {
        "дети: нет".to_string()
    } else {
        format!("дети: {}", children.join(", "))
    };
    let mut line = format!("{} — {}; {}", parent.name, parent.user_id, kids);
    if let Some(login) = login {
        line.push_str(&format!("; вход: {login}"));
    }
    line
}

fn users_text(users: &[User]) -> String {
    if users.is_empty() {
        return "В кабинете пока нет учеников и родителей".to_string();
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
    use crate::config::{BehaviorSettings, Configs};
    use crate::web::testing;
    use teloxide::types::InlineKeyboardButtonKind;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{AppSettings, MaterialKind, PaymentMode, ReminderRecipient};
    use crate::service::now_utc;
    use crate::text;
    use chrono::TimeDelta;
    use std::sync::{Arc, Mutex, RwLock};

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
    fn webapp_button_is_appended_only_with_url() {
        let monday = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let url = Url::parse("https://app.example.ru").unwrap();

        assert_eq!(
            with_webapp(welcome(&Role::Tutor, monday), None).keyboard,
            welcome(&Role::Tutor, monday).keyboard
        );

        let tutor = with_webapp(welcome(&Role::Tutor, monday), Some(&url));
        let rows = &tutor.keyboard.inline_keyboard;
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            welcome(&Role::Tutor, monday).keyboard.inline_keyboard[0]
        );
        assert_eq!(rows[1].len(), 1);
        assert_eq!(rows[1][0].text, "Открыть приложение");
        assert_eq!(
            rows[1][0].kind,
            InlineKeyboardButtonKind::WebApp(WebAppInfo { url: url.clone() })
        );

        let empty = with_webapp(flow::Screen::new("x", keyboards::none()), Some(&url));
        assert_eq!(empty.keyboard.inline_keyboard.len(), 1);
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
                price: None,
                lesson_minutes: None,
                payment_mode_individual: PaymentMode::Package,
                payment_mode_group: PaymentMode::Package,
                payment_reminder_recipient: ReminderRecipient::Student,
            }),
            monday,
        );
        assert_eq!(
            student.text,
            "Здравствуйте, Иван! Ваши ближайшие уроки и кнопка «Не смогу» — в /my"
        );
        assert!(buttons(&student).is_empty());

        let parent = welcome(
            &Role::Parent(Parent {
                id: 1,
                user_id: 2001,
                name: "Ольга".to_string(),
                active: true,
            }),
            monday,
        );
        assert_eq!(parent.text, "Здравствуйте, Ольга! Дети: /children");
        assert!(buttons(&parent).is_empty());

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
    fn parse_invite_parent_args() {
        assert_eq!(parse_invite_parent("Ольга"), Ok(("Ольга", None)));
        assert_eq!(
            parse_invite_parent(" Ольга , мама Маши "),
            Ok(("Ольга", Some("мама Маши")))
        );
        // Запятые внутри заметки сохраняются.
        assert_eq!(
            parse_invite_parent("Ольга, мама Маши, тётя"),
            Ok(("Ольга", Some("мама Маши, тётя")))
        );
        // Пустая заметка после запятой — то же, что её нет.
        assert_eq!(parse_invite_parent("Ольга,   "), Ok(("Ольга", None)));
        assert!(parse_invite_parent("").is_err());
        assert!(parse_invite_parent("   ").is_err());
        assert!(parse_invite_parent(", мама Маши").is_err());
        assert_eq!(
            parse_invite_parent(""),
            Err("Использование: /inviteparent <имя>[, заметка], например /inviteparent Ольга, мама Маши")
        );
    }

    #[test]
    fn parse_parent_phone_args() {
        // Имя, телефон и заметка; запятые внутри заметки сохраняются.
        assert_eq!(
            parse_parent_phone("Ольга, +7 999 123-45-67, мама Маши"),
            Ok(("Ольга", "+7 999 123-45-67", Some("мама Маши")))
        );
        assert_eq!(
            parse_parent_phone("Ольга, +7 999 123-45-67, мама Маши, тётя"),
            Ok(("Ольга", "+7 999 123-45-67", Some("мама Маши, тётя")))
        );
        // Пробелы по краям имени, телефона и заметки убираются.
        assert_eq!(
            parse_parent_phone("  Ольга ,  +7 999 123-45-67 ,  мама Маши  "),
            Ok(("Ольга", "+7 999 123-45-67", Some("мама Маши")))
        );
        // Заметки нет: весь остаток после первой запятой — телефон.
        assert_eq!(
            parse_parent_phone("Ольга, +7 999 123-45-67"),
            Ok(("Ольга", "+7 999 123-45-67", None))
        );
        // Пустая заметка после запятой — то же, что её нет.
        assert_eq!(
            parse_parent_phone("Ольга, +7 999 123-45-67,   "),
            Ok(("Ольга", "+7 999 123-45-67", None))
        );
        assert!(parse_parent_phone("").is_err());
        assert!(parse_parent_phone("   ").is_err());
        assert!(parse_parent_phone("Ольга").is_err());
        assert!(parse_parent_phone("Ольга,").is_err());
        assert!(parse_parent_phone("Ольга,  ").is_err());
        assert!(parse_parent_phone(", +7 999 123-45-67").is_err());
        assert!(parse_parent_phone("Ольга,, мама Маши").is_err());
        assert_eq!(
            parse_parent_phone("Ольга"),
            Err("Использование: /parentphone <имя>, <телефон>[, заметка], например /parentphone Ольга, +7 999 123-45-67, мама Маши")
        );
    }

    #[test]
    fn parse_del_parent_args() {
        assert_eq!(
            parse_del_parent(" @olga "),
            Ok(StudentRef::Username("olga"))
        );
        assert_eq!(parse_del_parent("55"), Ok(StudentRef::Id(55)));
        assert!(parse_del_parent("").is_err());
        assert!(parse_del_parent("@olga Ольга").is_err());
        assert_eq!(
            parse_del_parent("ольга"),
            Err("Использование: /delparent @username или /delparent <id>")
        );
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
        assert_eq!(names, ["/start", "/help", "/my", "/children"]);
    }

    #[test]
    fn parent_commands_only_help_and_children() {
        let names: Vec<_> = Command::parent_commands()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert_eq!(names, ["/help", "/children"]);
    }

    #[test]
    fn my_and_children_need_a_private_chat_for_every_role() {
        let roles = [
            Role::Tutor,
            Role::Student(Student {
                id: 1,
                user_id: 1001,
                name: "Иван".to_string(),
                note: None,
                active: true,
                price: None,
                lesson_minutes: None,
                payment_mode_individual: PaymentMode::Package,
                payment_mode_group: PaymentMode::Package,
                payment_reminder_recipient: ReminderRecipient::Student,
            }),
            Role::Parent(Parent {
                id: 1,
                user_id: 2001,
                name: "Ольга".to_string(),
                active: true,
            }),
            Role::Stranger,
        ];
        for role in &roles {
            for cmd in [
                Command::Add,
                Command::AddGroup(String::new()),
                Command::Week,
                Command::Homework,
                Command::AddStudent(String::new()),
                Command::Students,
                Command::DelStudent(String::new()),
                Command::Users,
                Command::Invite(String::new()),
                Command::InvitePhone(String::new()),
                Command::InviteParent(String::new()),
                Command::ParentPhone(String::new()),
                Command::Parents,
                Command::DelParent(String::new()),
            ] {
                assert!(cmd.needs_private_chat(role));
            }
            // /my и /children открывают личные данные любой роли.
            assert!(Command::My.needs_private_chat(role));
            assert!(Command::Children.needs_private_chat(role));
            // /help и /start в группе отвечают безопасно.
            assert!(!Command::Help.needs_private_chat(role));
            assert!(!Command::Start(String::new()).needs_private_chat(role));
        }
    }

    #[test]
    fn new_commands_tutor_only() {
        assert!(Command::InviteParent(String::new()).is_tutor_only());
        assert!(Command::ParentPhone(String::new()).is_tutor_only());
        assert!(Command::Parents.is_tutor_only());
        assert!(Command::DelParent(String::new()).is_tutor_only());
        // /children не команда репетитора, но работает только в личном чате.
        assert!(!Command::Children.is_tutor_only());
        // Command не реализует Debug, поэтому сравнение через PartialEq.
        assert!(
            Command::parse("/inviteparent Ольга", "").unwrap()
                == Command::InviteParent("Ольга".to_string())
        );
        assert!(
            Command::parse("/parentphone Ольга, +7 999 123-45-67", "").unwrap()
                == Command::ParentPhone("Ольга, +7 999 123-45-67".to_string())
        );
        assert!(Command::parse("/parents", "").unwrap() == Command::Parents);
        assert!(
            Command::parse("/delparent 55", "").unwrap() == Command::DelParent("55".to_string())
        );
        assert!(Command::parse("/children", "").unwrap() == Command::Children);
    }

    #[test]
    fn homework_command_is_tutor_only() {
        assert!(Command::Homework.is_tutor_only());
        // Command не реализует Debug, поэтому сравнение через PartialEq.
        assert!(Command::parse("/homework", "").unwrap() == Command::Homework);
        // Меню репетитора: команда есть, описание — из doc-комментария.
        let all = Command::bot_commands();
        let hw = all.iter().find(|c| c.command == "/homework").unwrap();
        assert_eq!(hw.description, "ДЗ: кто сдал, кто нет");
        // Публичное и родительское меню команду не показывают.
        assert!(!Command::public_commands().iter().any(|c| c.command == "/homework"));
        assert!(!Command::parent_commands().iter().any(|c| c.command == "/homework"));
    }

    #[tokio::test]
    async fn homework_answer_overview_and_guard() {
        let (db, path) = open("homework-answer").await;
        seed_tutor(&db).await;
        let config = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        // Пустой обзор: дружелюбная подсказка, кнопок нет.
        answer(
            bot.clone(),
            text_message(1, "/homework"),
            Command::Homework,
            ctx(&config, &db),
        )
        .await
        .unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![(
                1,
                "📝 ДЗ пока нет: прикрепите задание кнопкой «📝 ДЗ» у урока".to_string()
            )]
        );

        // Урок с заданием и сроком: строка обзора и кнопка карточки.
        let masha = testing::student(&db, 42, "Маша").await;
        let start = testing::tomorrow(&config, 11);
        let due = testing::tomorrow(&config, 18);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(masha.id),
                &[UtcInterval::new(
                    start.and_utc(),
                    start.and_utc() + TimeDelta::hours(1),
                )],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        db.set_homework_due(id, Some(due.and_utc())).await.unwrap();

        answer(
            bot.clone(),
            text_message(1, "/homework"),
            Command::Homework,
            ctx(&config, &db),
        )
        .await
        .unwrap();
        let expected = format!(
            "📝 ДЗ: кто сдал, кто нет\nМаша — {} — ⏰ {} — Сдали: 0 из 1",
            text::short_moment(start),
            text::short_moment(due)
        );
        assert_eq!(testing::sent(&log).last().unwrap(), &(1, expected));
        let entry = log.lock().unwrap().last().unwrap().clone();
        let rows = entry["reply_markup"]["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].as_array().unwrap().len(), 1);
        assert_eq!(
            rows[0][0]["text"],
            format!("{} Маша", text::short_moment(start))
        );
        assert_eq!(rows[0][0]["callback_data"], format!("ls:{id}"));

        // Ученик и посторонний: команда только для репетитора.
        for user_id in [42, 777] {
            answer(
                bot.clone(),
                text_message(user_id, "/homework"),
                Command::Homework,
                ctx(&config, &db),
            )
            .await
            .unwrap();
            assert_eq!(
                testing::sent(&log).last().unwrap(),
                &(user_id, "Эта команда только для репетитора".to_string())
            );
        }

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn command_resolution_error_answers_with_error_text() {
        let (db, path) = open("command-resolution-error").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        // Битая строка настроек: конфиг кабинета не собирается.
        db.save_app_settings(&AppSettings {
            reminder_minutes: String::new(),
            ..base.behavior().to_row()
        })
        .await
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        answer(
            bot,
            text_message(1, "/start"),
            Command::parse("/start", "").unwrap(),
            ctx(&base, &db),
        )
        .await
        .unwrap();

        // Ровно один ответ с общим текстом ошибки, а не подсказка постороннего.
        assert_eq!(
            testing::sent(&log),
            vec![(1, "Что-то пошло не так, попробуйте ещё раз".to_string())]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn registration_prompt_hidden_when_flag_off() {
        let (db, path) = open("registration-prompt").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let open = Arc::new(Config {
            webapp_url: Some(Url::parse("https://app.example.ru").unwrap()),
            ..config()
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        // Флаг закрыт по умолчанию: прежний текст постороннего и пустая клавиатура.
        answer(
            bot.clone(),
            text_message(777, "/start"),
            Command::Start(String::new()),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![(777, format!("Здравствуйте! {STRANGER_HINT}"))]
        );
        let body = log.lock().unwrap().last().unwrap().clone();
        assert_eq!(body["reply_markup"]["inline_keyboard"], serde_json::json!([]));

        // Флаг открыт: приветствие макета, кнопка регистрации и приложение.
        answer(
            bot.clone(),
            text_message(777, "/start"),
            Command::Start(String::new()),
            ctx(&open, &db).with_registration(true),
        )
        .await
        .unwrap();
        let sent = testing::sent(&log);
        assert!(
            sent.last()
                .unwrap()
                .1
                .starts_with("Здравствуйте! Здесь можно создать профиль репетитора"),
            "{}",
            sent.last().unwrap().1
        );
        let body = log.lock().unwrap().last().unwrap().clone();
        let rows = body["reply_markup"]["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows[0][0]["text"], "Стать репетитором");
        assert_eq!(rows[0][0]["callback_data"], "rg:s");
        assert_eq!(rows[1][0]["text"], "Открыть приложение");

        // Ученик с открытым флагом получает своё приветствие и не видит CTA.
        testing::student(&db, 42, "Маша").await;
        answer(
            bot,
            text_message(42, "/start"),
            Command::Start(String::new()),
            ctx(&open, &db).with_registration(true),
        )
        .await
        .unwrap();
        let sent = testing::sent(&log);
        assert!(sent.last().unwrap().1.starts_with("Здравствуйте, Маша!"));
        let body = log.lock().unwrap().last().unwrap().clone();
        assert!(!body.to_string().contains("rg:s"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    fn config() -> Config {
        Config {
            behavior: RwLock::new(BehaviorSettings {
                reminders: vec![1440],
                payment_reminders: vec![3],
                homework_reminders: vec![24],
                ..BehaviorSettings::test_default()
            }),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: Some(Url::parse("https://site.example.ru").unwrap()),
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        }
    }

    /// Контекст диспетчера для теста: общий конфиг, свой кэш и база без кабинета.
    fn ctx(base: &Arc<Config>, db: &Db) -> AppContext {
        AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone())
    }

    /// Кабинет 1, как на старте: `tutors` и строку `users` создаёт bootstrap.
    async fn seed_tutor(db: &Db) {
        db.bootstrap_owner(testing::TUTOR_ID).await.unwrap();
    }

    /// Второй активный кабинет вместе со своей строкой `users`: `tutors.id`
    /// ссылается на `users.id`, bootstrap создаёт только первый.
    async fn add_tutor(db: &Db, id: i64, name: &str) {
        db.exec_test_sql(&format!(
            "INSERT INTO users (id, name) VALUES ({id}, '{name}');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES ({id}, '{name}', 'active', '2026-12-10 10:00:00', '2026-12-10 10:00:00')"
        ))
        .await
        .unwrap();
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-commands-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    /// Текстовое сообщение в личном чате (как src/bot/homework.rs).
    fn text_message(user_id: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Ученик"},
            "chat": {"id": user_id, "type": "private", "first_name": "Ученик"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// То же сообщение в группе: отправитель репетитор, но ответ увидят все.
    fn group_message(user_id: i64, chat_id: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Репетитор"},
            "chat": {"id": chat_id, "type": "group", "title": "Группа"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// Как `answer`: каждый, кто пишет боту, сохраняется в users до обработки.
    async fn user(db: &Db, id: i64, name: &str) {
        db.upsert_user(&User {
            id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
    }

    /// Токен из ответа бота: после `/#/login/`, до конца строки.
    fn token_of(text: &str) -> String {
        text.split("/#/login/")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn weblogin_reply_creates_token() {
        let (db, path) = open("weblogin").await;
        seed_tutor(&db).await;
        let config = config();
        db.upsert_user(&User {
            id: 42,
            username: None,
            name: "Маша".to_string(),
        })
        .await
        .unwrap();
        db.add_student(42, "Маша", None).await.unwrap();

        // Ссылку выдаёт кабинет отправителя, а не общий дескриптор.
        let scoped = db.scoped(testing::TUTOR_ID);
        let msg = text_message(42, "/start weblogin");
        let text = web_login_reply(&config, &scoped, &msg).await.unwrap();
        assert!(text.contains("https://site.example.ru/#/login/"));
        assert!(text.contains("10 минут"));
        let token = token_of(&text);
        assert_eq!(token.len(), 20);
        assert!(token.chars().all(|c| c.is_ascii_alphanumeric()));
        // Строка создана для отправителя и обменивается на его id.
        let now = config.now().with_timezone(&Utc);
        assert_eq!(db.take_web_login(&token, now).await.unwrap(), Ok(42));

        // Репетитору ссылка тоже выдаётся.
        let msg = text_message(1, "/start weblogin");
        let text = web_login_reply(&config, &scoped, &msg).await.unwrap();
        assert_eq!(db.take_web_login(&token_of(&text), now).await.unwrap(), Ok(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn weblogin_records_resolved_tutor() {
        let (db, path) = open("weblogin-tutor").await;
        seed_tutor(&db).await;
        let config = config();

        // Дескриптор кабинета выдаёт ссылку входа; строку `tutor_id` проверяет
        // db-тест: пул бота тестам не виден.
        let msg = text_message(1, "/start weblogin");
        let text = web_login_reply(&config, &db.scoped(testing::TUTOR_ID), &msg)
            .await
            .unwrap();
        assert!(text.contains("https://site.example.ru/#/login/"));
        let token = token_of(&text);
        assert_eq!(token.len(), 20);
        assert!(token.chars().all(|c| c.is_ascii_alphanumeric()));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn weblogin_stranger_and_no_sender() {
        let (db, path) = open("weblogin-stranger").await;
        let config = config();

        // Посторонний и деактивированный ученик — текст STRANGER.
        let msg = text_message(777, "/start weblogin");
        assert_eq!(web_login_reply(&config, &db, &msg).await, Some(STRANGER.to_string()));
        db.upsert_user(&User {
            id: 43,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        db.add_student(43, "Пётр", None).await.unwrap();
        db.deactivate_student(43).await.unwrap();
        let msg = text_message(43, "/start weblogin");
        assert_eq!(web_login_reply(&config, &db, &msg).await, Some(STRANGER.to_string()));

        // Сообщение без отправителя — фиксированный текст ошибки.
        let no_sender: Message = serde_json::from_value(serde_json::json!({
            "message_id": 2,
            "chat": {"id": 1, "type": "private", "first_name": "Ученик"},
            "date": 0,
            "text": "/start weblogin",
        }))
        .unwrap();
        let text = web_login_reply(&config, &db, &no_sender).await.unwrap();
        assert!(text.contains("Не удалось создать ссылку"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn weblogin_disabled_falls_through() {
        let (db, path) = open("weblogin-off").await;
        let config = Config {
            site_url: None,
            ..config()
        };
        let msg = text_message(1, "/start weblogin");
        // None — сигнал обработчику звать join (неизвестное приглашение).
        assert_eq!(web_login_reply(&config, &db, &msg).await, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn weblogin_in_group_creates_no_token() {
        let (db, path) = open("weblogin-group").await;
        seed_tutor(&db).await;
        let config = config();
        let msg = group_message(1, -100, "/start weblogin");

        let text = web_login_reply(&config, &db.scoped(1), &msg).await.unwrap();
        assert_eq!(text, WEB_LOGIN_PRIVATE);
        // Токен не создан: в группе нечего перехватывать.
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM web_logins")
                .await
                .unwrap(),
            0
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_start_shows_no_role_or_buttons() {
        let (db, path) = open("group-start").await;
        seed_tutor(&db).await;
        testing::student(&db.scoped(1), 42, "Иван").await;
        let base = Arc::new(Config {
            webapp_url: Some(Url::parse("https://app.example.ru").unwrap()),
            ..config()
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        for user_id in [1, 42] {
            answer(
                bot.clone(),
                group_message(user_id, -100, "/start"),
                Command::Start(String::new()),
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        let sent = testing::sent(&log);
        assert_eq!(sent.len(), 2);
        for (_, text) in &sent {
            assert_eq!(text, GROUP_START);
        }
        let group_bodies = log.lock().unwrap();
        for body in group_bodies.iter() {
            assert!(body.get("reply_markup").is_none(), "{body}");
        }
        assert!(!group_bodies.iter().any(|body| body.to_string().contains("Иван")));
        drop(group_bodies);

        // В личке приветствие репетитора с кнопками остаётся прежним.
        answer(
            bot,
            text_message(1, "/start"),
            Command::Start(String::new()),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        let log = log.lock().unwrap();
        let body = log.last().unwrap();
        assert!(body["reply_markup"].to_string().contains("➕ Записать"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// `/start <токен>` в группе — не приглашение: payload не разбирается,
    /// приглашение не тратится, имя ученика в группу не уходит. В личке та же
    /// ссылка работает как обычно.
    #[tokio::test]
    async fn group_start_payload_does_not_accept_invite() {
        let (db, path) = open("group-start-invite").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = base.now().with_timezone(&Utc);
        let token = invite::new_token();
        db.create_invite(
            &token,
            "Маша",
            None,
            InviteKind::Student,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();

        // Группа: фиксированный текст, без имени и кнопок; токен не тронут.
        answer(
            bot.clone(),
            group_message(42, -100, &format!("/start {token}")),
            Command::Start(token.clone()),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        let sent = testing::sent(&log);
        assert_eq!(sent, vec![(-100, GROUP_START.to_string())]);
        assert!(db.student_by_user_id(42).await.unwrap().is_none());
        assert_eq!(
            db.invite_scope(&token).await.unwrap().unwrap().2,
            None,
            "групповой /start не должен тратить приглашение"
        );
        assert!(!log.lock().unwrap()[0].to_string().contains("Маша"));

        // Личка: та же ссылка принимается, ученик и уведомление на месте.
        answer(
            bot,
            text_message(42, &format!("/start {token}")),
            Command::Start(token.clone()),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        let sent = testing::sent(&log);
        assert_eq!(sent[0], (-100, GROUP_START.to_string()));
        let last = sent.last().unwrap();
        assert_eq!(last.0, 42);
        assert!(last.1.starts_with("Готово, Маша, вы в списке учеников"));
        assert!(db.student_by_user_id(42).await.unwrap().unwrap().active);
        assert_eq!(db.invite_scope(&token).await.unwrap().unwrap().2, Some(42));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_my_and_children_reveal_no_account_data() {
        let (db, path) = open("group-my-children").await;
        seed_tutor(&db).await;
        let ivan = testing::student(&db, 42, "Иван").await;
        let masha = testing::student(&db, 43, "Маша").await;
        let parent = testing::parent(&db, 55, "Ольга").await;
        db.link_child(parent.id, masha.id).await.unwrap();
        let base = Arc::new(config());
        let start = testing::tomorrow(&base, 11).and_utc();
        let Booking::Added(_) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[UtcInterval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        for (user_id, command, input) in [
            (42, Command::My, "/my"),
            (42, Command::Children, "/children"),
            (55, Command::My, "/my"),
            (55, Command::Children, "/children"),
        ] {
            answer(
                bot.clone(),
                group_message(user_id, -100, input),
                command,
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        let sent = testing::sent(&log);
        assert_eq!(sent, vec![(-100, PRIVATE_CHAT.to_string()); 4]);
        assert!(!sent.iter().any(|(_, text)| text.contains("Иван")));
        assert!(!sent.iter().any(|(_, text)| text.contains("Маша")));
        let bodies = log.lock().unwrap();
        for body in bodies.iter() {
            assert!(body.get("reply_markup").is_none(), "{body}");
        }
        drop(bodies);

        // В личке родитель по-прежнему видит список детей.
        answer(
            bot,
            text_message(55, "/children"),
            Command::Children,
            ctx(&base, &db),
        )
        .await
        .unwrap();
        let sent = testing::sent(&log);
        assert!(sent.last().unwrap().1.starts_with("Ваши дети: Маша"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_chat_gets_no_tenant_data_or_credentials() {
        let (db, path) = open("group-guard").await;
        seed_tutor(&db).await;
        testing::student(&db.scoped(1), 42, "Иван").await;
        let base = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        let commands = [
            Command::Users,
            Command::Parents,
            Command::Students,
            Command::Invite("Маша".to_string()),
            Command::ParentPhone("Ольга, +7 999 123-45-67".to_string()),
        ];
        for cmd in commands {
            answer(
                bot.clone(),
                group_message(1, -100, "/команда"),
                cmd,
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        // Публичная команда в группе по-прежнему работает.
        answer(
            bot,
            group_message(1, -100, "/help"),
            Command::Help,
            ctx(&base, &db),
        )
        .await
        .unwrap();

        let sent = testing::sent(&log);
        assert_eq!(sent.len(), 6);
        for (_, text) in &sent[..5] {
            assert_eq!(text, PRIVATE_CHAT);
        }
        assert!(sent[5].1.contains("/start"), "{}", sent[5].1);
        assert!(!sent.iter().any(|(_, text)| text.contains("Иван")));

        // Обработчики не дошли до записи: ни приглашения, ни пароля родителя.
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM invites")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM web_accounts")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM parents")
                .await
                .unwrap(),
            0
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn telegram_link_reply_merges() {
        let (db, path) = open("telegram-link-merge").await;
        let config = config();
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = config.now().with_timezone(&Utc);
        db.create_telegram_link(
            "link-token",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(42, ""), "link-token").await;
        assert!(text.contains("Готово"));
        assert!(text.contains("/my"));
        assert!(db.student_by_user_id(42).await.unwrap().is_some());

        // Ровно одно уведомление репетитору в chat 1.
        let sent = testing::sent(&log);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, 1);
        assert!(sent[0].1.contains("привязал Telegram"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Уведомление о привязке уходит владельцу строки, а не базовому кабинету:
    /// web-аккаунт создан вторым репетитором.
    #[tokio::test]
    async fn telegram_link_reply_notifies_row_owner() {
        let (db, path) = open("telegram-link-owner").await;
        seed_tutor(&db).await;
        db.exec_test_sql(
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Второй');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
        )
        .await
        .unwrap();
        let config = config();
        let web = db
            .scoped(2)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = config.now().with_timezone(&Utc);
        db.scoped(2)
            .create_telegram_link(
                "link-token",
                web.student.user_id,
                now,
                web_login::expires_at(now),
            )
            .await
            .unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(42, ""), "link-token").await;
        assert!(text.contains("/my"));
        assert_eq!(
            testing::sent(&log),
            vec![(
                2,
                format!("Ученик {} привязал Telegram к web-аккаунту", web.student.name)
            )]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Уведомление идёт владельцу действующей роли: активный родитель важнее
    /// неактивного ученика из другого кабинета.
    #[tokio::test]
    async fn telegram_link_reply_notifies_effective_role_owner() {
        let (db, path) = open("telegram-link-effective").await;
        seed_tutor(&db).await;
        db.exec_test_sql(
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Второй');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
        )
        .await
        .unwrap();
        let config = config();
        let web = db
            .scoped(2)
            .create_web_parent("Ольга", "89991234567")
            .await
            .unwrap()
            .unwrap();
        // Неактивный ученик в том же кабинете не перетягивает адресата с
        // активного родителя; чужой кабинет в источниках слияния запрещён.
        db.exec_test_sql(&format!(
            "INSERT INTO students (user_id, name, active, owner_id)
             VALUES ({}, 'Маша', 0, 2)",
            web.parent.user_id
        ))
        .await
        .unwrap();
        let now = config.now().with_timezone(&Utc);
        db.scoped(2)
            .create_telegram_link(
                "link-token",
                web.parent.user_id,
                now,
                web_login::expires_at(now),
            )
            .await
            .unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(42, ""), "link-token").await;
        assert!(text.contains("/children"));
        assert_eq!(
            testing::sent(&log),
            vec![(
                2,
                format!(
                    "Родитель {} привязал Telegram к web-аккаунту",
                    web.parent.name
                )
            )]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Строка без владельца в базе с кабинетом — неразличимый адресат: ответ
    /// приходит, а уведомление не уходит вместо догадки о кабинете.
    #[tokio::test]
    async fn telegram_link_reply_skips_unverified_owner() {
        let (db, path) = open("telegram-link-unverified").await;
        seed_tutor(&db).await;
        let config = config();
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        db.exec_test_sql("UPDATE students SET owner_id = NULL")
            .await
            .unwrap();
        let now = config.now().with_timezone(&Utc);
        db.create_telegram_link(
            "link-token",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(42, ""), "link-token").await;
        assert!(text.contains("/my"));
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn telegram_link_reply_refusals() {
        let (db, path) = open("telegram-link-refusals").await;
        let config = config();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = config.now().with_timezone(&Utc);

        // Активный ученик: этот Telegram уже используется, токен не тратится.
        db.upsert_user(&User {
            id: 43,
            username: None,
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        db.add_student(43, "Пётр", None).await.unwrap();
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        db.create_telegram_link(
            "tok-active",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();
        let text = telegram_link_reply(&bot, &config, &db, &text_message(43, ""), "tok-active").await;
        assert!(text.starts_with("Этот Telegram уже используется"));
        assert_eq!(
            db.accept_telegram_link("tok-active", &user_model(100), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Неактивный ученик — посторонний по роли, но строка блокирует слияние.
        db.deactivate_student(43).await.unwrap();
        let web = db
            .create_web_student("Пётр", None, "89990000002")
            .await
            .unwrap()
            .unwrap();
        db.create_telegram_link(
            "tok-inactive",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(43, ""), "tok-inactive").await;
        assert!(text.starts_with("Этот Telegram уже был в списках"));
        assert_eq!(
            db.accept_telegram_link("tok-inactive", &user_model(101), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Репетитор.
        let web = db
            .create_web_student("Анна", None, "89990000003")
            .await
            .unwrap()
            .unwrap();
        db.create_telegram_link(
            "tok-tutor",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();
        let text = telegram_link_reply(&bot, &config, &db, &text_message(1, ""), "tok-tutor").await;
        assert!(text.starts_with("Этот Telegram уже используется"));
        assert_eq!(
            db.accept_telegram_link("tok-tutor", &user_model(102), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Неизвестный токен.
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(104, ""), "no-such-token").await;
        assert_eq!(text, "Ссылка не найдена. Создайте новую в приложении.");

        // Уже использованный токен.
        let web = db
            .create_web_student("Иван", None, "89990000004")
            .await
            .unwrap()
            .unwrap();
        db.create_telegram_link(
            "tok-used",
            web.student.user_id,
            now,
            web_login::expires_at(now),
        )
        .await
        .unwrap();
        assert_eq!(
            db.accept_telegram_link("tok-used", &user_model(103), now)
                .await
                .unwrap(),
            Ok(())
        );
        let text = telegram_link_reply(&bot, &config, &db, &text_message(105, ""), "tok-used").await;
        assert_eq!(text, "Ссылка уже использована. Создайте новую в приложении.");

        // Просроченный токен.
        let web = db
            .create_web_student("Ольга", None, "89990000005")
            .await
            .unwrap()
            .unwrap();
        let old = now - TimeDelta::minutes(11);
        db.create_telegram_link("tok-expired", web.student.user_id, old, web_login::expires_at(old))
            .await
            .unwrap();
        let text =
            telegram_link_reply(&bot, &config, &db, &text_message(106, ""), "tok-expired").await;
        assert_eq!(
            text,
            "Срок действия ссылки истёк. Создайте новую в приложении."
        );

        // Отказы не отправляли уведомлений.
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Пользователь для `accept_telegram_link` в тестах бота.
    fn user_model(id: i64) -> User {
        User {
            id,
            username: None,
            name: "Гость".to_string(),
        }
    }

    #[test]
    fn start_link_prefix_routes() {
        // teloxide сохраняет полезную нагрузку как есть; ветку `link_` выбирает answer.
        match Command::parse("/start link_abc", "").unwrap() {
            Command::Start(token) => assert_eq!(token, "link_abc"),
            _ => panic!("ожидалась команда Start"),
        }
    }

    #[test]
    fn parse_invite_phone_args() {
        // Имя, телефон и заметка; запятые внутри заметки сохраняются.
        assert_eq!(
            parse_invite_phone("Маша, +7 999 123-45-67, 9 класс"),
            Ok(("Маша", "+7 999 123-45-67", Some("9 класс")))
        );
        assert_eq!(
            parse_invite_phone("Маша, +7 999 123-45-67, 9 класс, группа 2"),
            Ok(("Маша", "+7 999 123-45-67", Some("9 класс, группа 2")))
        );
        // Пробелы по краям имени, телефона и заметки убираются.
        assert_eq!(
            parse_invite_phone("  Маша ,  +7 999 123-45-67 ,  9 класс  "),
            Ok(("Маша", "+7 999 123-45-67", Some("9 класс")))
        );
        // Заметки нет: весь остаток после первой запятой — телефон.
        assert_eq!(
            parse_invite_phone("Маша, +7 999 123-45-67"),
            Ok(("Маша", "+7 999 123-45-67", None))
        );
        // Пустая заметка после запятой — то же, что её нет.
        assert_eq!(
            parse_invite_phone("Маша, +7 999 123-45-67,   "),
            Ok(("Маша", "+7 999 123-45-67", None))
        );
        assert!(parse_invite_phone("").is_err());
        assert!(parse_invite_phone("   ").is_err());
        assert!(parse_invite_phone("Маша").is_err());
        assert!(parse_invite_phone("Маша,").is_err());
        assert!(parse_invite_phone("Маша,  ").is_err());
        assert!(parse_invite_phone(", +7 999 123-45-67").is_err());
        assert!(parse_invite_phone("Маша,, 9 класс").is_err());
        assert_eq!(
            parse_invite_phone("Маша"),
            Err("Использование: /invitephone <имя>, <телефон>[, заметка], например /invitephone Маша, +7 999 123-45-67, 9 класс")
        );
    }

    #[test]
    fn invitephone_is_tutor_only() {
        assert!(Command::InvitePhone(String::new()).is_tutor_only());
        // teloxide отдаёт всё после первого пробела как есть, без обрезки.
        // Command не реализует Debug, поэтому сравнение через PartialEq.
        assert!(
            Command::parse("/invitephone Маша, +7 999 123-45-67, 9 класс", "").unwrap()
                == Command::InvitePhone("Маша, +7 999 123-45-67, 9 класс".to_string())
        );
    }

    #[tokio::test]
    async fn invitephone_success_reply() {
        let (db, path) = open("invitephone").await;
        let config = config();

        let text = invite_phone(&config, &db, "Маша, +7 999 123-45-67, 9 класс").await;
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "Ученик без Telegram добавлен: Маша");
        assert_eq!(lines[1], "Вход в браузере: https://site.example.ru");
        assert_eq!(lines[2], "Логин: 79991234567");
        // Пароль случайный: проверяем только длину, не значение.
        let password = lines[3].strip_prefix("Пароль: ").unwrap();
        assert_eq!(password.chars().count(), 10);
        assert_eq!(
            lines[4],
            "Пароль показывается один раз — передайте его ученику."
        );

        // Ученик создан: имя и заметка сохранены, id отрицательный (без Telegram).
        let students = db.active_students().await.unwrap();
        assert_eq!(students.len(), 1);
        assert_eq!(students[0].name, "Маша");
        assert_eq!(students[0].note, Some("9 класс".to_string()));
        assert!(students[0].user_id < 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invitephone_refusals() {
        let (db, path) = open("invitephone-refusals").await;
        let config = config();

        // Плохой телефон отказывает и ничего не создаёт.
        assert_eq!(
            invite_phone(&config, &db, "Маша, abc").await,
            "Укажите телефон: от 10 до 15 цифр"
        );
        assert!(db.active_students().await.unwrap().is_empty());

        // Дубль номера в другой записи (8… нормализуется в тот же 7…).
        let text = invite_phone(&config, &db, "Маша, +7 999 123-45-67").await;
        assert_eq!(text.lines().count(), 5);
        assert_eq!(
            invite_phone(&config, &db, "Дубль, 89991234567").await,
            "Этот номер уже используется для входа"
        );

        // Плохие аргументы — точный текст использования.
        assert_eq!(
            invite_phone(&config, &db, "Маша").await,
            "Использование: /invitephone <имя>, <телефон>[, заметка], например /invitephone Маша, +7 999 123-45-67, 9 класс"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invitephone_address_fallback_and_omission() {
        let (db, path) = open("invitephone-address").await;

        // Без site_url адрес берётся из webapp_url, хвостовой «/» убирается.
        let fallback = Config {
            site_url: None,
            webapp_url: Some(Url::parse("https://app.example.ru/base/").unwrap()),
            ..config()
        };
        let text = invite_phone(&fallback, &db, "Маша, +7 999 000-00-01").await;
        assert!(text.contains("Вход в браузере: https://app.example.ru/base\n"));

        // site_url важнее webapp_url.
        let priority = Config {
            webapp_url: Some(Url::parse("https://app.example.ru").unwrap()),
            ..config()
        };
        let text = invite_phone(&priority, &db, "Маша, +7 999 000-00-02").await;
        assert!(text.contains("Вход в браузере: https://site.example.ru\n"));

        // Оба адреса не заданы: строка адреса отсутствует, ученик всё равно создан.
        let no_address = Config {
            site_url: None,
            webapp_url: None,
            ..config()
        };
        let text = invite_phone(&no_address, &db, "Маша, +7 999 000-00-03").await;
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(!text.contains("Вход в браузере"));
        assert!(lines[1].starts_with("Логин: "));
        assert_eq!(db.active_students().await.unwrap().len(), 3);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn inviteparent_success_reply() {
        let (db, path) = open("inviteparent").await;
        let config = config();
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::telegram_stub().await);

        let text = invite_parent(&bot, &config, &db, "Ольга, мама Маши").await;
        assert!(text.contains("Приглашение для родителя «Ольга»"));
        let link = format!("https://t.me/{}?start=", testing::BOT_USERNAME);
        assert!(text.contains(&link));
        // Токен из ссылки реально создаёт родителя (kind=parent).
        let token = text.split("?start=").nth(1).unwrap().trim();
        let now = config.now().with_timezone(&Utc);
        user(&db, 777, "Ольга").await;
        let parent = db
            .accept_parent_invite(token, 777, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        assert_eq!(parent.name, "Ольга");
        assert_eq!(parent.user_id, 777);
        assert!(parent.active);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parentphone_success_reply() {
        let (db, path) = open("parentphone").await;
        let config = config();

        let text = parent_phone(&config, &db, "Ольга, +7 999 123-45-67, мама Маши").await;
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], "Родитель без Telegram добавлен: Ольга");
        assert_eq!(lines[1], "Вход в браузере: https://site.example.ru");
        assert_eq!(lines[2], "Логин: 79991234567");
        // Пароль случайный: проверяем только длину, не значение.
        let password = lines[3].strip_prefix("Пароль: ").unwrap();
        assert_eq!(password.chars().count(), 10);
        assert_eq!(
            lines[4],
            "Пароль показывается один раз — передайте его родителю."
        );
        assert_eq!(lines[5], "Заметка: мама Маши");

        // Родитель создан: имя сохранено, id отрицательный (без Telegram).
        // Заметка только показана в ответе: в Parent нет поля note.
        let parents = db.active_parents().await.unwrap();
        assert_eq!(parents.len(), 1);
        assert_eq!(parents[0].name, "Ольга");
        assert!(parents[0].user_id < 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parentphone_refusals() {
        let (db, path) = open("parentphone-refusals").await;
        let config = config();

        // Плохой телефон отказывает и ничего не создаёт.
        assert_eq!(
            parent_phone(&config, &db, "Ольга, abc").await,
            "Укажите телефон: от 10 до 15 цифр"
        );
        assert!(db.active_parents().await.unwrap().is_empty());

        // Дубль номера в другой записи (8… нормализуется в тот же 7…).
        let text = parent_phone(&config, &db, "Ольга, +7 999 123-45-67").await;
        assert_eq!(text.lines().count(), 5);
        assert_eq!(
            parent_phone(&config, &db, "Дубль, 89991234567").await,
            "Этот номер уже используется для входа"
        );

        // Плохие аргументы — точный текст использования.
        assert_eq!(
            parent_phone(&config, &db, "Ольга").await,
            "Использование: /parentphone <имя>, <телефон>[, заметка], например /parentphone Ольга, +7 999 123-45-67, мама Маши"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parents_list_text() {
        let (db, path) = open("parents-list").await;
        assert_eq!(parents_list(&db).await, "Родителей пока нет");

        testing::parent(&db, 55, "Ольга").await;
        let web = people::create_web_parent(&db, "Пётр", "+7 999 000-00-01")
            .await
            .unwrap()
            .unwrap();
        let student = testing::student(&db, 42, "Маша").await;
        db.link_child(web.parent.id, student.id).await.unwrap();

        let text = parents_list(&db).await;
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        // Порядок по имени: Ольга раньше Петра.
        assert_eq!(lines[0], "Ольга — 55; дети: нет");
        assert_eq!(lines[1], "Пётр — -1; дети: Маша; вход: 79990000001");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parents_list_login_stays_with_its_workspace() {
        let (db, path) = open("parents-login-scope").await;
        seed_tutor(&db).await;
        add_tutor(&db, 2, "Второй").await;
        let web = db
            .scoped(1)
            .create_web_parent("Ольга", "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        // Тот же человек — родитель и во втором кабинете, но вход выдан первым.
        testing::parent(&db.scoped(2), web.parent.user_id, "Ольга").await;

        let own = parents_list(&db.scoped(1)).await;
        assert!(own.contains(&format!("вход: {}", web.login)), "{own}");
        let other = parents_list(&db.scoped(2)).await;
        assert!(other.contains("Ольга"), "{other}");
        assert!(!other.contains("вход:"), "{other}");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn del_parent_reply() {
        let (db, path) = open("del-parent").await;
        testing::parent(&db, 55, "Ольга").await;

        assert_eq!(del_parent(&db, "55").await, "Родитель убран: Ольга");
        assert_eq!(
            del_parent(&db, "55").await,
            "Ольга сейчас не в списке родителей"
        );
        assert_eq!(
            del_parent(&db, "").await,
            "Использование: /delparent @username или /delparent <id>"
        );
        // Пользователя нет среди родителей кабинета — общий отказ без
        // подтверждения, что аккаунт вообще существует.
        assert_eq!(del_parent(&db, "999").await, "Родителя нет в списке");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn del_student_removes_web_id_and_hides_foreign() {
        let (db, path) = open("del-web-student").await;
        seed_tutor(&db).await;
        add_tutor(&db, 2, "Второй").await;
        let own = db
            .scoped(1)
            .create_web_student("Маша", None, "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        let foreign = db
            .scoped(2)
            .create_web_student("Нина", None, "+7 999 123-45-68")
            .await
            .unwrap()
            .unwrap();
        let own_id = own.student.user_id;
        assert!(own_id < 0);

        // Синтетический web-id своего кабинета удаляется.
        assert_eq!(
            del_student(&db.scoped(1), &own_id.to_string()).await,
            "Ученик убран: Маша"
        );
        assert_eq!(
            del_student(&db.scoped(1), &own_id.to_string()).await,
            "Маша сейчас не в списке учеников"
        );
        // Обычный Telegram-ученик по @username по-прежнему удаляется.
        db.upsert_user(&User {
            id: 55,
            username: Some("ivan".to_string()),
            name: "Иван".to_string(),
        })
        .await
        .unwrap();
        db.scoped(1).add_student(55, "Иван", None).await.unwrap();
        assert_eq!(
            del_student(&db.scoped(1), "@ivan").await,
            "Ученик убран: Иван"
        );

        // Чужой web-id и чужой username: общий отказ, имя не утекает.
        let text = del_student(&db.scoped(1), &foreign.student.user_id.to_string()).await;
        assert_eq!(text, "Ученика нет в списке");
        assert!(!text.contains("Нина"), "{text}");
        db.upsert_user(&User {
            id: 42,
            username: Some("petr".to_string()),
            name: "Пётр".to_string(),
        })
        .await
        .unwrap();
        db.scoped(2).add_student(42, "Пётр", None).await.unwrap();
        assert_eq!(
            del_student(&db.scoped(1), "@petr").await,
            "Ученика нет в списке"
        );
        assert_eq!(
            del_student(&db.scoped(1), "@nobody").await,
            "Ученика нет в списке"
        );

        // Чужой ученик не тронут.
        assert!(
            db.scoped(2)
                .student_by_user_id(foreign.student.user_id)
                .await
                .unwrap()
                .unwrap()
                .active
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn del_parent_removes_web_id_and_hides_foreign() {
        let (db, path) = open("del-web-parent").await;
        seed_tutor(&db).await;
        add_tutor(&db, 2, "Второй").await;
        let own = db
            .scoped(1)
            .create_web_parent("Ольга", "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        let foreign = db
            .scoped(2)
            .create_web_parent("Нина", "+7 999 123-45-68")
            .await
            .unwrap()
            .unwrap();
        let own_id = own.parent.user_id;
        assert!(own_id < 0);

        assert_eq!(
            del_parent(&db.scoped(1), &own_id.to_string()).await,
            "Родитель убран: Ольга"
        );
        assert_eq!(
            del_parent(&db.scoped(1), &own_id.to_string()).await,
            "Ольга сейчас не в списке родителей"
        );

        let text = del_parent(&db.scoped(1), &foreign.parent.user_id.to_string()).await;
        assert_eq!(text, "Родителя нет в списке");
        assert!(!text.contains("Нина"), "{text}");
        assert_eq!(
            del_parent(&db.scoped(1), "@nobody").await,
            "Родителя нет в списке"
        );
        assert!(
            db.scoped(2)
                .parent_by_user_id(foreign.parent.user_id)
                .await
                .unwrap()
                .unwrap()
                .active
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn my_parent_hint() {
        let (db, path) = open("my-parent").await;
        let config = config();
        let parent = testing::parent(&db, 55, "Ольга").await;
        let msg = text_message(55, "/my");
        let screen = my(&config, &db, &Role::Parent(parent), &msg).await;
        assert_eq!(screen.text, "Дети: /children");
        assert!(screen.keyboard.inline_keyboard.is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn my_parent_webapp() {
        let (db, path) = open("my-parent-webapp").await;
        let config = Config {
            webapp_url: Some(Url::parse("https://app.example.ru").unwrap()),
            ..config()
        };
        let parent = testing::parent(&db, 55, "Ольга").await;
        let screen = my(
            &config,
            &db,
            &Role::Parent(parent),
            &text_message(55, "/my"),
        )
        .await;
        assert_eq!(screen.text, "Дети: /children");
        let rows = &screen.keyboard.inline_keyboard;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].text, "Открыть приложение");
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stranger_role_does_not_gain_tutor_day() {
        let (db, path) = open("my-stranger-role").await;
        // id конфига — bootstrap-репетитор: прежний повтор Role::of выдал бы ему
        // кабинет даже после приостановки, хотя резолвер уже вернул Stranger.
        let config = config();
        assert_eq!(config.id, 1);

        let screen = my(&config, &db, &Role::Stranger, &text_message(1, "/my")).await;
        assert_eq!(screen.text, "Вы пока не записаны к репетитору");
        assert!(screen.keyboard.inline_keyboard.is_empty());

        assert_eq!(
            children(&config, &db, &Role::Stranger, &text_message(1, "/children"))
                .await
                .text,
            CHILDREN_HINT
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn children_screen() {
        let (db, path) = open("children").await;
        let url = Url::parse("https://app.example.ru").unwrap();
        let with_app = Config {
            webapp_url: Some(url.clone()),
            ..config()
        };
        let config = config();
        let parent = testing::parent(&db, 55, "Ольга").await;

        // Детей пока нет.
        let screen = children(
            &config,
            &db,
            &Role::Parent(parent.clone()),
            &text_message(55, "/children"),
        )
        .await;
        assert_eq!(
            screen.text,
            "Пока нет привязанных учеников. Попросите репетитора привязать детей"
        );

        let student = testing::student(&db, 42, "Маша").await;
        db.link_child(parent.id, student.id).await.unwrap();
        let screen = children(
            &config,
            &db,
            &Role::Parent(parent.clone()),
            &text_message(55, "/children"),
        )
        .await;
        assert_eq!(
            screen.text,
            "Ваши дети: Маша. Занятия, ДЗ и тесты — в приложении"
        );
        assert!(screen.keyboard.inline_keyboard.is_empty());

        // С включённым webapp в личке — кнопка «Открыть приложение».
        let screen = children(
            &with_app,
            &db,
            &Role::Parent(parent.clone()),
            &text_message(55, "/children"),
        )
        .await;
        let rows = &screen.keyboard.inline_keyboard;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].text, "Открыть приложение");
        assert_eq!(
            rows[0][0].kind,
            InlineKeyboardButtonKind::WebApp(WebAppInfo { url })
        );

        // Ученик и посторонний получают подсказку.
        assert_eq!(
            children(
                &config,
                &db,
                &Role::Student(student.clone()),
                &text_message(42, "/children"),
            )
            .await
            .text,
            CHILDREN_HINT
        );
        assert_eq!(
            children(&config, &db, &Role::Stranger, &text_message(777, "/children"))
                .await
                .text,
            CHILDREN_HINT
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn help_parent_filtered() {
        let (db, path) = open("help-parent").await;
        let parent = testing::parent(&db, 55, "Ольга").await;
        let student = testing::student(&db, 42, "Маша").await;

        let names = |role: &Role| -> Vec<String> {
            help_commands(role)
                .into_iter()
                .map(|command| command.command)
                .collect()
        };
        assert_eq!(names(&Role::Parent(parent)), ["/help", "/children"]);
        let public = names(&Role::Student(student));
        assert_ne!(public, ["/help", "/children"]);
        // Посторонний видит тот же публичный набор, что и ученик.
        assert_eq!(names(&Role::Stranger), public);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_rejects_parent() {
        let (db, path) = open("join-parent").await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let parent = testing::parent(&db, 55, "Ольга").await;
        // Отказ по роли не требует сети: токен любой, Bot не ходит в API.
        let bot = Bot::new("123456:test-token");
        let msg = text_message(55, "/start any-token");
        assert_eq!(
            join(&bot, &ctx, Role::Parent(parent), &msg, "any-token").await,
            "Вы уже в списке родителей. Дети: /children"
        );
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_parent_invite() {
        let (db, path) = open("join-parent-invite").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = base.now().with_timezone(&Utc);

        let token = invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();

        // Stranger принимает родительское приглашение в кабинет строки приглашения.
        user(&db, 777, "Ольга").await;
        let text = join(&bot, &ctx, Role::Stranger, &text_message(777, "/start"), &token).await;
        assert_eq!(
            text,
            "Готово, Ольга, вы в списке родителей. Здесь будут приходить уведомления о детях, \
             а их занятия всегда можно посмотреть командой /children"
        );
        let parent = db.parent_by_user_id(777).await.unwrap().unwrap();
        assert_eq!(parent.name, "Ольга");
        assert!(parent.active);
        assert_eq!(db.active_tutor(777).await.unwrap(), Some(1));
        // Репетитору кабинета ушло одно уведомление.
        assert_eq!(
            testing::sent(&log),
            vec![(1, "Новый родитель по приглашению: Ольга".to_string())]
        );

        // Тот же токен второму Stranger — уже использовано.
        user(&db, 778, "Дубль").await;
        assert_eq!(
            join(&bot, &ctx, Role::Stranger, &text_message(778, "/start"), &token).await,
            "Это приглашение уже использовано. Попросите репетитора прислать новую ссылку"
        );
        assert!(db.parent_by_user_id(778).await.unwrap().is_none());

        // Отказы по роли случаются до траты приглашения.
        let token = invite::new_token();
        db.create_invite(
            &token,
            "Пётр",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        // Репетитор (config.id == 1).
        assert_eq!(
            join(&bot, &ctx, Role::Tutor, &text_message(1, "/start"), &token).await,
            "Это ссылка для родителя: перешлите её ему. Сами вы по ней в родители не попадёте"
        );
        let student = testing::student(&db, 42, "Маша").await;
        assert_eq!(
            join(&bot, &ctx, Role::Student(student), &text_message(42, "/start"), &token).await,
            "Вы уже в списке учеников. Ваши уроки: /my"
        );
        let parent = testing::parent(&db, 55, "Ольга").await;
        assert_eq!(
            join(&bot, &ctx, Role::Parent(parent), &text_message(55, "/start"), &token).await,
            "Вы уже в списке родителей. Дети: /children"
        );
        // Приглашение не потрачено: другой Stranger всё ещё может принять.
        user(&db, 779, "Пётр").await;
        let text = join(&bot, &ctx, Role::Stranger, &text_message(779, "/start"), &token).await;
        assert!(text.starts_with("Готово, Пётр, вы в списке родителей"));

        // Регресс: ученическое приглашение по-прежнему создаёт ученика с прежним текстом.
        let token = invite::new_token();
        db.create_invite(
            &token,
            "Маша",
            None,
            InviteKind::Student,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        user(&db, 888, "Маша").await;
        let text = join(&bot, &ctx, Role::Stranger, &text_message(888, "/start"), &token).await;
        assert_eq!(
            text,
            "Готово, Маша, вы в списке учеников. Здесь будут приходить напоминания \
             об уроках, а ваши уроки всегда можно посмотреть командой /my"
        );
        assert!(db.student_by_user_id(888).await.unwrap().unwrap().active);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_retry_by_same_user_after_deactivation() {
        let (db, path) = open("join-retry").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::telegram_stub().await);
        let now = base.now().with_timezone(&Utc);

        let token = invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();

        user(&db, 777, "Ольга").await;
        let text = join(&bot, &ctx, Role::Stranger, &text_message(777, "/start"), &token).await;
        assert!(text.starts_with("Готово, Ольга, вы в списке родителей"));
        let first = db.parent_by_user_id(777).await.unwrap().unwrap();

        // Убранный родитель возвращается по той же ссылке с тем же id.
        db.deactivate_parent(777).await.unwrap();
        let text = join(&bot, &ctx, Role::Stranger, &text_message(777, "/start"), &token).await;
        assert!(text.starts_with("Готово, Ольга, вы в списке родителей"));
        let again = db.parent_by_user_id(777).await.unwrap().unwrap();
        assert_eq!(again.id, first.id);
        assert!(again.active);
        assert_eq!(db.active_tutor(777).await.unwrap(), Some(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_active_replay_is_idempotent_and_quiet() {
        let (db, path) = open("join-active-replay").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = base.now().with_timezone(&Utc);

        let token = invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        user(&db, 777, "Ольга").await;

        let text = join(&bot, &ctx, Role::Stranger, &text_message(777, "/start"), &token).await;
        assert!(text.starts_with("Готово, Ольга, вы в списке родителей"));
        let first = db.parent_by_user_id(777).await.unwrap().unwrap();
        assert!(first.active);
        assert_eq!(db.active_tutor(777).await.unwrap(), Some(1));
        assert_eq!(
            testing::sent(&log),
            vec![(1, "Новый родитель по приглашению: Ольга".to_string())]
        );

        // Повтор своей же ссылки, пока запись активна: успех, тот же id, без
        // второго уведомления репетитору.
        let text = join(
            &bot,
            &ctx,
            Role::Parent(first.clone()),
            &text_message(777, "/start"),
            &token,
        )
        .await;
        assert!(text.starts_with("Готово, Ольга, вы в списке родителей"));
        let again = db.parent_by_user_id(777).await.unwrap().unwrap();
        assert_eq!(again.id, first.id);
        assert!(again.active);
        assert_eq!(db.active_tutor(777).await.unwrap(), Some(1));
        assert_eq!(testing::sent(&log).len(), 1);
        let notices = testing::sent(&log).len();

        // То же для ученического приглашения: активный ученик по своей ссылке
        // реактивируется без второго уведомления.
        let student_token = invite::new_token();
        db.create_invite(
            &student_token,
            "Пётр",
            None,
            InviteKind::Student,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        user(&db, 778, "Пётр").await;
        let text = join(
            &bot,
            &ctx,
            Role::Stranger,
            &text_message(778, "/start"),
            &student_token,
        )
        .await;
        assert!(text.starts_with("Готово, Пётр, вы в списке учеников"));
        let student = db.student_by_user_id(778).await.unwrap().unwrap();
        assert_eq!(testing::sent(&log).len(), notices + 1);

        let text = join(
            &bot,
            &ctx,
            Role::Student(student),
            &text_message(778, "/start"),
            &student_token,
        )
        .await;
        assert!(text.starts_with("Готово, Пётр, вы в списке учеников"));
        assert_eq!(testing::sent(&log).len(), notices + 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_simultaneous_same_user_accepts_notify_once() {
        let (db, path) = open("join-simultaneous").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = base.now().with_timezone(&Utc);

        let token = invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        user(&db, 777, "Ольга").await;

        // Два одновременных нажатия одной ссылки одним пользователем: транзакция
        // принятия решает, кто первый, а кто повтор, поэтому оба получают успех,
        // а уведомление уходит не больше одного раза.
        let msg = text_message(777, "/start");
        let (first, second) = tokio::join!(
            join(&bot, &ctx, Role::Stranger, &msg, &token),
            join(&bot, &ctx, Role::Stranger, &msg, &token),
        );
        assert!(first.starts_with("Готово, Ольга, вы в списке родителей"));
        assert!(second.starts_with("Готово, Ольга, вы в списке родителей"));
        assert_eq!(testing::sent(&log).len(), 1);
        let parent = db.parent_by_user_id(777).await.unwrap().unwrap();
        assert!(parent.active);
        assert_eq!(db.active_tutor(777).await.unwrap(), Some(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_replay_after_expiry_is_expired() {
        let (db, path) = open("join-expired-replay").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = base.now().with_timezone(&Utc);

        // Приглашение уже принято этим пользователем, но срок истёк.
        let past = now - TimeDelta::days(8);
        let token = invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            past,
            past + TimeDelta::days(7),
        )
        .await
        .unwrap();
        user(&db, 777, "Ольга").await;
        let parent = db
            .accept_parent_invite(&token, 777, past + TimeDelta::hours(1))
            .await
            .unwrap()
            .unwrap()
            .value;

        let text = join(
            &bot,
            &ctx,
            Role::Parent(parent),
            &text_message(777, "/start"),
            &token,
        )
        .await;
        assert_eq!(
            text,
            "Срок действия приглашения истёк. Попросите репетитора прислать новую ссылку"
        );
        // Просроченный повтор ничего не уведомляет.
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_unrelated_active_member_keeps_invite_unused() {
        let (db, path) = open("join-unrelated-active").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let bot = Bot::new("123456:test-token");
        let now = base.now().with_timezone(&Utc);

        let token = invite::new_token();
        db.create_invite(
            &token,
            "Пётр",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        // Участник другого приглашения (used_by пуст) отказом ссылку не тратит.
        let parent = testing::parent(&db, 55, "Ольга").await;
        assert_eq!(
            join(&bot, &ctx, Role::Parent(parent), &text_message(55, "/start"), &token).await,
            "Вы уже в списке родителей. Дети: /children"
        );
        let scope = db.invite_scope(&token).await.unwrap().unwrap();
        assert_eq!(scope.2, None);

        // Приглашение по-прежнему доступно постороннему.
        user(&db, 778, "Пётр").await;
        let text = join(&bot, &ctx, Role::Stranger, &text_message(778, "/start"), &token).await;
        assert!(text.starts_with("Готово, Пётр, вы в списке родителей"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Активный участник по чужой использованной или просроченной ссылке
    /// слышит установленный текст про состояние ссылки, а не «уже в списке».
    #[tokio::test]
    async fn join_link_state_texts_win_over_membership() {
        let (db, path) = open("join-link-state").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let bot = Bot::new("123456:test-token");
        let now = base.now().with_timezone(&Utc);
        let parent = testing::parent(&db, 55, "Ольга").await;

        // Ссылку уже принял другой.
        let used = invite::new_token();
        db.create_invite(
            &used,
            "Пётр",
            None,
            InviteKind::Parent,
            now,
            invite::expires_at(now),
        )
        .await
        .unwrap();
        user(&db, 778, "Пётр").await;
        db.accept_parent_invite(&used, 778, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            join(
                &bot,
                &ctx,
                Role::Parent(parent.clone()),
                &text_message(55, "/start"),
                &used,
            )
            .await,
            "Это приглашение уже использовано. Попросите репетитора прислать новую ссылку"
        );

        // Срок ссылки истёк.
        let past = now - TimeDelta::days(8);
        let expired = invite::new_token();
        db.create_invite(
            &expired,
            "Пётр",
            None,
            InviteKind::Parent,
            past,
            past + TimeDelta::days(7),
        )
        .await
        .unwrap();
        assert_eq!(
            join(
                &bot,
                &ctx,
                Role::Parent(parent),
                &text_message(55, "/start"),
                &expired,
            )
            .await,
            "Срок действия приглашения истёк. Попросите репетитора прислать новую ссылку"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_unknown_token_keeps_sender_texts() {
        let (db, path) = open("join-unknown").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let bot = Bot::new("123456:test-token");

        // Токена нет: текст, как до слайса, зависит от роли отправителя.
        assert_eq!(
            join(&bot, &ctx, Role::Stranger, &text_message(777, "/start"), "missing").await,
            "Приглашение не найдено. Попросите репетитора прислать новую ссылку"
        );
        let student = testing::student(&db, 42, "Маша").await;
        assert_eq!(
            join(&bot, &ctx, Role::Student(student), &text_message(42, "/start"), "missing").await,
            "Вы уже в списке учеников. Ваши уроки: /my"
        );
        assert_eq!(
            join(&bot, &ctx, Role::Tutor, &text_message(1, "/start"), "missing").await,
            "Это ссылка для ученика: перешлите её ему. Сами вы по ней в ученики не попадёте"
        );
        // Ни приглашения, ни членства обработчик не создал и не потратил.
        assert!(db.invite_by_token("missing").await.unwrap().is_none());
        assert!(db.student_by_user_id(777).await.unwrap().is_none());
        assert!(db.parent_by_user_id(777).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn join_lookup_error_log_omits_invite_token() {
        let (db, path) = open("join-lookup-log").await;
        seed_tutor(&db).await;
        db.exec_test_sql("DROP TABLE invites").await.unwrap();
        let base = Arc::new(config());
        let ctx = ctx(&base, &db);
        let bot = Bot::new("123456:test-token");
        let synthetic = "synthetic-invite-token-7d4b2e9f";
        testing::install_log_capture();

        let reply = join(
            &bot,
            &ctx,
            Role::Stranger,
            &text_message(777, "/start"),
            synthetic,
        )
        .await;
        assert_eq!(
            reply,
            "Не удалось принять приглашение, попробуйте ещё раз позже"
        );
        let logs = testing::captured_logs();
        assert!(
            logs.iter().any(|line| line.contains("Не удалось найти приглашение для 777")),
            "{logs:?}"
        );
        assert!(
            !logs.iter().any(|line| line.contains(synthetic)),
            "{logs:?}"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn users_text_empty_workspace() {
        assert_eq!(
            users_text(&[]),
            "В кабинете пока нет учеников и родителей"
        );
    }

    #[tokio::test]
    async fn users_lists_only_the_callers_people() {
        let (db, path) = open("users-scope").await;
        seed_tutor(&db).await;
        add_tutor(&db, 2, "Второй").await;
        testing::student(&db.scoped(1), 42, "Иван").await;
        testing::parent(&db.scoped(1), 55, "Ольга").await;
        testing::student(&db.scoped(2), 66, "Мария").await;

        let base = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        answer(
            bot.clone(),
            text_message(1, "/users"),
            Command::Users,
            ctx(&base, &db),
        )
        .await
        .unwrap();
        answer(
            bot,
            text_message(2, "/users"),
            Command::Users,
            ctx(&base, &db),
        )
        .await
        .unwrap();

        let sent = testing::sent(&log);
        let text_for = |chat: i64| {
            sent.iter()
                .find(|(id, _)| *id == chat)
                .map(|(_, text)| text.as_str())
                .unwrap()
        };
        let first = text_for(1);
        assert!(first.contains("Иван"), "{first}");
        assert!(first.contains("Ольга"), "{first}");
        assert!(!first.contains("Мария"), "{first}");
        let second = text_for(2);
        assert!(second.contains("Мария"), "{second}");
        assert!(!second.contains("Иван"), "{second}");
        assert!(!second.contains("Ольга"), "{second}");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
