use teloxide::{types::BotCommand, utils::command::BotCommands};

#[derive(BotCommands, PartialEq, Clone)]
#[command(rename_rule = "lowercase")]
pub enum Command {
    /// show welcome
    Start,
    /// show help
    Help,
    /// WIP
    Add,
    /// WIP
    Week,
    /// WIP
    My,
    /// ECHO MESSAGE
    Echo(String),
    /// add student: @username or id, then optional name
    AddStudent(String),
    /// list active students
    Students,
    /// remove student: @username or id
    DelStudent(String),
    /// list users who wrote to the bot
    Users,
}

impl Command {
    /// Единственное место, где перечислены команды репетитора.
    pub fn is_tutor_only(&self) -> bool {
        matches!(
            self,
            Command::Add
                | Command::Week
                | Command::AddStudent(_)
                | Command::Students
                | Command::DelStudent(_)
                | Command::Users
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn public_commands_hide_tutor_only() {
        let names: Vec<_> = Command::public_commands()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert_eq!(names, ["/start", "/help", "/my", "/echo"]);
    }
}
