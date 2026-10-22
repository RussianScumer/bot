use bot::commands::{Command, StudentRef, parse_add_student, parse_del_student};
use config::Config;
use db::Db;
use log;
use models::{Student, User};
use pretty_env_logger;
use std::sync::Arc;
use teloxide::{
    prelude::*,
    types::{BotCommandScope, Recipient},
    utils::command::BotCommands,
};
use tokio;
mod bot;
mod callback;
mod config;
mod db;
mod models;
mod notify;
mod reminders;
mod schedule;
mod text;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    pretty_env_logger::init();
    log::info!("Starting bot...");

    let config = Arc::new(Config::from_env()?);
    let db = Db::connect(&config.database_url).await?;
    let bot = Bot::from_env();

    // Меню команд не критично для работы, поэтому ошибку только логируем.
    // Например, "chat not found", если репетитор ещё не писал боту.
    if let Err(err) = set_command_menus(&bot, &config).await {
        log::warn!("Не удалось обновить меню команд: {err}");
    }

    let handler = Update::filter_message()
        .filter_command::<Command>()
        .endpoint(answer);

    Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![config, db])
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;

    Ok(())
}

/// Всем показываем только общие команды, репетитору в личном чате — все.
async fn set_command_menus(bot: &Bot, config: &Config) -> ResponseResult<()> {
    bot.set_my_commands(Command::public_commands()).await?;
    bot.set_my_commands(Command::bot_commands())
        .scope(BotCommandScope::Chat {
            chat_id: Recipient::Id(ChatId(config.id)),
        })
        .await?;
    Ok(())
}

async fn answer(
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
        Command::Start => {
            if let Some(user) = &msg.from {
                let mut result = String::new();
                result.push_str("Help to see commands");
                result.push_str(" ");
                result.push_str(user.username.as_deref().unwrap_or("no username"));
                bot.send_message(msg.chat.id, "Help to see commands")
                    .await?;
            }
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
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Week => {
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Add => {
            bot.send_message(msg.chat.id, "WIP").await?;
        }
        Command::Echo(text) => {
            if let Some(user) = &msg.from {
                let mut result = String::new();
                result.push_str(&text);
                result.push_str(" ");
                result.push_str(user.username.as_deref().unwrap_or("no username"));
                bot.send_message(msg.chat.id, result).await?;
            }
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
    }
    Ok(())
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

    // В личном чате id чата совпадает с id пользователя. Ученик уже есть
    // в users, значит писал боту, но мог его заблокировать: ученик при этом
    // всё равно добавлен, просто сообщаем репетитору.
    let notice = format!("Вас добавили к репетитору {tutor}");
    match bot.send_message(ChatId(student.user_id), notice).await {
        Ok(_) => format!("Ученик добавлен: {}", student.name),
        Err(err) => {
            log::warn!("Не удалось уведомить ученика {}: {err}", student.user_id);
            format!(
                "Ученик добавлен: {}, но сообщение ему не доставлено",
                student.name
            )
        }
    }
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
