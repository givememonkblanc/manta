pub mod fs;
pub mod remote;
pub mod system;
pub mod web;
pub mod workflow;

// Re-export module paths for backwards-compatible imports.
pub use fs::search;
pub use system::{git, process, shell};
pub use workflow::{ask, memory, todo};

pub use ask::AskUserQuestionTool;
pub use fs::ReadSkillTool;
pub use remote::{register_remote_device_tools, register_remote_device_tools_with_token};
use rustcode_core::ToolRegistry;

pub fn register_coding_tools(registry: &mut ToolRegistry) {
    registry.register(fs::ReadFileTool);
    registry.register(fs::ReadImageTool);
    registry.register(fs::WriteFileTool);
    registry.register(fs::EditFileTool);
    registry.register(fs::ApplyPatchTool);
    registry.register(fs::ListDirTool);
    registry.register(search::GlobFilesTool);
    registry.register(search::GrepSearchTool);
    registry.register(git::GitStatusTool);
    registry.register(git::GitDiffTool);
    registry.register(git::GitLogTool);
    registry.register(shell::RunCommandTool);
    registry.register(todo::TodoWriteTool::new());
    registry.register(memory::MemoryReadTool);
    registry.register(memory::MemoryWriteTool);
    registry.register(web::WebSearchTool::new());
    registry.register(web::WebFetchTool::new());
    registry.register(ask::AskUserQuestionTool::non_interactive());

    let proc_mgr = process::ProcessManager::new();
    registry.register(process::StartBackgroundTool::new(proc_mgr.clone()));
    registry.register(process::ReadBackgroundTool::new(proc_mgr.clone()));
    registry.register(process::StopBackgroundTool::new(proc_mgr));
}

#[cfg(test)]
mod tests;
