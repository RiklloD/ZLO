//! Static subagent direction prompts.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectionId {
    General,
    Explorer,
    Coder,
    Planner,
}

const GENERAL_DIRECTION: &str = include_str!("general.md");
const EXPLORER_DIRECTION: &str = include_str!("explorer.md");
const CODER_DIRECTION: &str = include_str!("coder.md");
const PLANNER_DIRECTION: &str = include_str!("planner.md");

pub fn direction_prompt(id: DirectionId) -> &'static str {
    match id {
        DirectionId::General => GENERAL_DIRECTION,
        DirectionId::Explorer => EXPLORER_DIRECTION,
        DirectionId::Coder => CODER_DIRECTION,
        DirectionId::Planner => PLANNER_DIRECTION,
    }
}
