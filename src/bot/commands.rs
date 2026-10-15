use teloxide::utils::command::BotCommands;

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
    AddStudent(String),
}
