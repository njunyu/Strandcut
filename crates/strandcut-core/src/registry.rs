//! Command registry: the single source of truth for command
//! metadata (FilmCraft study tier 2 #9).
//!
//! Every user-facing command has a stable id, bilingual label
//! and description, a menu category, an optional default
//! shortcut (plus an optional alias), an enablement
//! requirement with a bilingual disabled reason, and the MCP
//! tool name that exposes it (when any). Consumers:
//! - GUI title bar / editing tray tooltips (label + effective
//!   shortcut from the user's [`Keymap`]),
//! - GUI keyboard dispatch (effective shortcut -> command id),
//! - Settings > Shortcuts editor (rebind / conflict / reset),
//! - MCP tool titles + descriptions (`strandcut-mcp`).
//!
//! Execution itself stays with each surface (GUI callbacks,
//! MCP dispatch over core commands); the registry owns only
//! metadata, so adding a command means one row here plus its
//! handler, and every surface picks the metadata up.

use std::collections::BTreeMap;
use std::fmt;

/// UI language for registry labels (core stays UI-free; the
/// app maps its own `Lang` onto this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLang {
    En,
    Zh,
}

/// What a command needs from the current editor state to be
/// enabled. Checked by [`CommandMeta::disabled_reason`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requirement {
    Always,
    CanUndo,
    CanRedo,
    HasSelection,
    HasMarkers,
    HasSource,
    NotExporting,
}

/// Editor state snapshot for enablement checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandContext {
    pub can_undo: bool,
    pub can_redo: bool,
    pub has_selection: bool,
    pub has_markers: bool,
    pub has_source: bool,
    pub exporting: bool,
}

/// Why a command is disabled, with bilingual user text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisabledReason {
    NothingToUndo,
    NothingToRedo,
    NoClipSelected,
    NoMarkers,
    NoSource,
    ExportRunning,
}

impl DisabledReason {
    pub fn text(&self, lang: UiLang) -> &'static str {
        match (self, lang) {
            (DisabledReason::NothingToUndo, UiLang::En) => "Nothing to undo",
            (DisabledReason::NothingToUndo, UiLang::Zh) => "没有可撤销的操作",
            (DisabledReason::NothingToRedo, UiLang::En) => "Nothing to redo",
            (DisabledReason::NothingToRedo, UiLang::Zh) => "没有可重做的操作",
            (DisabledReason::NoClipSelected, UiLang::En) => "Select a clip first",
            (DisabledReason::NoClipSelected, UiLang::Zh) => "请先选中片段",
            (DisabledReason::NoMarkers, UiLang::En) => "No markers yet",
            (DisabledReason::NoMarkers, UiLang::Zh) => "尚无标记",
            (DisabledReason::NoSource, UiLang::En) => {
                "Select a media item for the Source monitor first"
            }
            (DisabledReason::NoSource, UiLang::Zh) => "请先在素材库选中素材到源监视器",
            (DisabledReason::ExportRunning, UiLang::En) => "Export in progress",
            (DisabledReason::ExportRunning, UiLang::Zh) => "正在导出",
        }
    }
}

/// One registry row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandMeta {
    /// Stable id, `area.action`; never renamed once shipped
    /// (persisted keymap overrides key on it).
    pub id: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    /// Menu / grouping category.
    pub category_en: &'static str,
    pub category_zh: &'static str,
    /// Default shortcut in canonical text form (`Ctrl+Shift+M`).
    pub default_shortcut: Option<&'static str>,
    /// Secondary alias that also triggers the command (not
    /// editable; conflict checks still respect it).
    pub also_shortcut: Option<&'static str>,
    pub requirement: Requirement,
    /// MCP tool exposing this command, when any.
    pub mcp_tool: Option<&'static str>,
    /// True when the GUI can dispatch it from the keyboard and
    /// the shortcut editor may rebind it.
    pub bindable: bool,
    pub description_en: &'static str,
    pub description_zh: &'static str,
}

impl CommandMeta {
    pub fn label(&self, lang: UiLang) -> &'static str {
        match lang {
            UiLang::En => self.label_en,
            UiLang::Zh => self.label_zh,
        }
    }

    pub fn category(&self, lang: UiLang) -> &'static str {
        match lang {
            UiLang::En => self.category_en,
            UiLang::Zh => self.category_zh,
        }
    }

    pub fn description(&self, lang: UiLang) -> &'static str {
        match lang {
            UiLang::En => self.description_en,
            UiLang::Zh => self.description_zh,
        }
    }

    pub fn default_binding(&self) -> Option<Shortcut> {
        self.default_shortcut
            .and_then(|text| Shortcut::parse(text).ok())
    }

    pub fn alias_binding(&self) -> Option<Shortcut> {
        self.also_shortcut
            .and_then(|text| Shortcut::parse(text).ok())
    }

    /// `None` when enabled in `ctx`, else the reason (for
    /// disabled tooltips / status text).
    pub fn disabled_reason(&self, ctx: &CommandContext) -> Option<DisabledReason> {
        match self.requirement {
            Requirement::Always => None,
            Requirement::CanUndo if ctx.can_undo => None,
            Requirement::CanUndo => Some(DisabledReason::NothingToUndo),
            Requirement::CanRedo if ctx.can_redo => None,
            Requirement::CanRedo => Some(DisabledReason::NothingToRedo),
            Requirement::HasSelection if ctx.has_selection => None,
            Requirement::HasSelection => Some(DisabledReason::NoClipSelected),
            Requirement::HasMarkers if ctx.has_markers => None,
            Requirement::HasMarkers => Some(DisabledReason::NoMarkers),
            Requirement::HasSource if ctx.has_source => None,
            Requirement::HasSource => Some(DisabledReason::NoSource),
            Requirement::NotExporting if !ctx.exporting => None,
            Requirement::NotExporting => Some(DisabledReason::ExportRunning),
        }
    }

    pub fn is_enabled(&self, ctx: &CommandContext) -> bool {
        self.disabled_reason(ctx).is_none()
    }

    /// Tooltip text: label, effective shortcut in parentheses
    /// when bound, and the disabled reason when disabled.
    pub fn tooltip(&self, lang: UiLang, keymap: &Keymap, ctx: &CommandContext) -> String {
        let mut text = self.label(lang).to_string();
        if let Some(shortcut) = keymap.effective(self.id) {
            text.push_str(&format!(" ({shortcut})"));
        }
        if let Some(reason) = self.disabled_reason(ctx) {
            text.push_str(&format!(" — {}", reason.text(lang)));
        }
        text
    }
}

/// The full registry, in menu order.
pub const COMMANDS: &[CommandMeta] = &[
    CommandMeta {
        id: "file.new",
        label_en: "New project",
        label_zh: "新建工程",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+N"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("project_new"),
        bindable: true,
        description_en: "Create a new empty project.",
        description_zh: "创建新的空工程。",
    },
    CommandMeta {
        id: "file.open",
        label_en: "Open project",
        label_zh: "打开工程",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+O"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("project_open"),
        bindable: true,
        description_en: "Open an existing project file.",
        description_zh: "打开已有工程文件。",
    },
    CommandMeta {
        id: "file.save",
        label_en: "Save project",
        label_zh: "保存工程",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+S"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("project_save"),
        bindable: true,
        description_en: "Save the open project.",
        description_zh: "保存当前工程。",
    },
    CommandMeta {
        id: "file.home",
        label_en: "Back to home",
        label_zh: "返回首页",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+0"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Return to the home page with recent projects (asks about unsaved changes first).",
        description_zh: "返回显示最近项目的首页（有未保存更改时先确认）。",
    },
    CommandMeta {
        id: "file.import_media",
        label_en: "Import media",
        label_zh: "导入素材",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+I"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("media_import"),
        bindable: true,
        description_en: "Import media files into the library.",
        description_zh: "将素材文件导入素材库。",
    },
    CommandMeta {
        id: "file.export_video",
        label_en: "Export video",
        label_zh: "导出视频",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: Some("Ctrl+E"),
        also_shortcut: None,
        requirement: Requirement::NotExporting,
        mcp_tool: Some("export_video"),
        bindable: true,
        description_en: "Export the timeline to a video file.",
        description_zh: "将时间线导出为视频文件。",
    },
    CommandMeta {
        id: "file.canvas",
        label_en: "Canvas settings",
        label_zh: "画布设置",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("timeline_set_canvas"),
        bindable: true,
        description_en: "Set canvas size and frame rate.",
        description_zh: "设置画布尺寸与帧率。",
    },
    CommandMeta {
        id: "app.settings",
        label_en: "Settings",
        label_zh: "设置",
        category_en: "App",
        category_zh: "应用",
        default_shortcut: Some("Ctrl+,"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Open or close the settings page.",
        description_zh: "打开或关闭设置页面。",
    },
    CommandMeta {
        id: "app.language",
        label_en: "Language",
        label_zh: "语言",
        category_en: "App",
        category_zh: "应用",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: false,
        description_en: "Switch the interface language.",
        description_zh: "切换界面语言。",
    },
    CommandMeta {
        id: "edit.undo",
        label_en: "Undo",
        label_zh: "撤销",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Ctrl+Z"),
        also_shortcut: None,
        requirement: Requirement::CanUndo,
        mcp_tool: Some("history_undo"),
        bindable: true,
        description_en: "Undo the last edit.",
        description_zh: "撤销上一步编辑。",
    },
    CommandMeta {
        id: "edit.redo",
        label_en: "Redo",
        label_zh: "重做",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Ctrl+Y"),
        also_shortcut: Some("Ctrl+Shift+Z"),
        requirement: Requirement::CanRedo,
        mcp_tool: Some("history_redo"),
        bindable: true,
        description_en: "Redo the last undone edit.",
        description_zh: "重做上一步撤销的编辑。",
    },
    CommandMeta {
        id: "edit.split",
        label_en: "Split clip at playhead",
        label_zh: "在播放头分割片段",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("S"),
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("clip_split"),
        bindable: true,
        description_en: "Split the selected clip at the playhead.",
        description_zh: "在播放头处分割选中片段。",
    },
    CommandMeta {
        id: "edit.delete",
        label_en: "Delete clip",
        label_zh: "删除片段",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Delete"),
        also_shortcut: Some("Backspace"),
        requirement: Requirement::HasSelection,
        mcp_tool: Some("clip_delete"),
        bindable: true,
        description_en: "Delete the selected clip, leaving a gap.",
        description_zh: "删除选中片段并留下空隙。",
    },
    CommandMeta {
        id: "edit.ripple_delete",
        label_en: "Ripple delete",
        label_zh: "波纹删除",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Shift+Delete"),
        also_shortcut: Some("Shift+Backspace"),
        requirement: Requirement::HasSelection,
        mcp_tool: None,
        bindable: true,
        description_en: "Delete the selected clip and close the gap.",
        description_zh: "删除选中片段并闭合空隙。",
    },
    CommandMeta {
        id: "edit.add_title",
        label_en: "Add title",
        label_zh: "添加标题",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("title_add"),
        bindable: true,
        description_en: "Add a title clip at the playhead.",
        description_zh: "在播放头添加标题片段。",
    },
    CommandMeta {
        id: "edit.add_subtitle",
        label_en: "Add subtitle",
        label_zh: "添加字幕",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("subtitle_add"),
        bindable: true,
        description_en: "Add a subtitle cue at the playhead.",
        description_zh: "在播放头添加字幕。",
    },
    CommandMeta {
        id: "edit.import_subtitles",
        label_en: "Import subtitles",
        label_zh: "导入字幕",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("subtitles_import"),
        bindable: true,
        description_en: "Import subtitles from an SRT/VTT file.",
        description_zh: "从 SRT/VTT 文件导入字幕。",
    },
    CommandMeta {
        id: "edit.export_subtitles",
        label_en: "Export subtitles",
        label_zh: "导出字幕",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("subtitles_export"),
        bindable: true,
        description_en: "Export subtitles to an SRT/VTT file.",
        description_zh: "将字幕导出为 SRT/VTT 文件。",
    },
    CommandMeta {
        id: "edit.cancel",
        label_en: "Cancel drag / close panel",
        label_zh: "取消拖拽 / 关闭面板",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Escape"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Cancel the current drag or close the open panel.",
        description_zh: "取消当前拖拽或关闭打开的面板。",
    },
    CommandMeta {
        id: "edit.ripple_trim_head",
        label_en: "Ripple trim head to playhead",
        label_zh: "波纹裁剪头部到播放头",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Q"),
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: None,
        bindable: true,
        description_en: "Ripple-trim the selected clip head to the playhead.",
        description_zh: "将选中片段头部波纹裁剪到播放头。",
    },
    CommandMeta {
        id: "edit.ripple_trim_tail",
        label_en: "Ripple trim tail to playhead",
        label_zh: "波纹裁剪尾部到播放头",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("W"),
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: None,
        bindable: true,
        description_en: "Ripple-trim the selected clip tail to the playhead.",
        description_zh: "将选中片段尾部波纹裁剪到播放头。",
    },
    CommandMeta {
        id: "edit.nudge_left",
        label_en: "Nudge clip one frame earlier",
        label_zh: "片段逐帧前移",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some(","),
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: None,
        bindable: true,
        description_en: "Move the selected clip one frame earlier.",
        description_zh: "将选中片段前移一帧。",
    },
    CommandMeta {
        id: "edit.nudge_right",
        label_en: "Nudge clip one frame later",
        label_zh: "片段逐帧后移",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("."),
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: None,
        bindable: true,
        description_en: "Move the selected clip one frame later.",
        description_zh: "将选中片段后移一帧。",
    },
    CommandMeta {
        id: "edit.insert",
        label_en: "Insert edit (source at playhead)",
        label_zh: "插入编辑（源片段到播放头）",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("F9"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Insert the Source in/out range at the playhead on the patched target track, shifting later clips right.",
        description_zh: "将源监视器入/出点范围插入播放头处的目标轨道，后续片段右移。",
    },
    CommandMeta {
        id: "edit.overwrite",
        label_en: "Overwrite edit (source at playhead)",
        label_zh: "覆盖编辑（源片段到播放头）",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("F10"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Overwrite the playhead range on the patched target track with the Source in/out range.",
        description_zh: "用源监视器入/出点范围覆盖播放头处目标轨道的内容。",
    },
    CommandMeta {
        id: "edit.lift",
        label_en: "Lift range (leave gap)",
        label_zh: "提升范围（留空）",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some(";"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Lift the program in/out range (or the selected clip) off its track, leaving a gap.",
        description_zh: "将节目入/出点范围（或选中片段）从轨道提升，留下空隙。",
    },
    CommandMeta {
        id: "edit.extract",
        label_en: "Extract range (close gap)",
        label_zh: "抽取范围（闭合）",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("'"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Extract the program in/out range (or the selected clip) and close the gap, sync-locked tracks following.",
        description_zh: "抽取节目入/出点范围（或选中片段）并闭合空隙，同步锁定轨道跟随。",
    },
    CommandMeta {
        id: "edit.mark_in",
        label_en: "Mark program in point",
        label_zh: "标记节目入点",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Shift+I"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Set the program (sequence) in point at the playhead.",
        description_zh: "在播放头处设置节目入点。",
    },
    CommandMeta {
        id: "edit.mark_out",
        label_en: "Mark program out point",
        label_zh: "标记节目出点",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Shift+O"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Set the program (sequence) out point at the playhead.",
        description_zh: "在播放头处设置节目出点。",
    },
    CommandMeta {
        id: "edit.clear_marks",
        label_en: "Clear program in/out",
        label_zh: "清除节目入/出点",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: Some("Ctrl+Shift+O"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Clear the program in and out points.",
        description_zh: "清除节目入点与出点。",
    },
    CommandMeta {
        id: "source.mark_in",
        label_en: "Mark source in point",
        label_zh: "标记源入点",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: Some("I"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Set the Source in point at the source position.",
        description_zh: "在源监视器当前位置设置入点。",
    },
    CommandMeta {
        id: "source.mark_out",
        label_en: "Mark source out point",
        label_zh: "标记源出点",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: Some("O"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Set the Source out point at the source position.",
        description_zh: "在源监视器当前位置设置出点。",
    },
    CommandMeta {
        id: "source.clear_marks",
        label_en: "Clear source in/out",
        label_zh: "清除源入/出点",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: Some("Ctrl+Shift+I"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Clear the Source in and out points.",
        description_zh: "清除源入点与出点。",
    },
    CommandMeta {
        id: "source.play_pause",
        label_en: "Play / pause source",
        label_zh: "播放 / 暂停源素材",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: Some("Shift+Space"),
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: true,
        description_en: "Play or pause the Source monitor (silent preview).",
        description_zh: "播放或暂停源监视器（无声预览）。",
    },
    CommandMeta {
        id: "source.append",
        label_en: "Append source to timeline",
        label_zh: "将源素材追加到时间线",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSource,
        mcp_tool: None,
        bindable: false,
        description_en: "Append the Source in/out range at the end of the target track.",
        description_zh: "将源入/出点范围追加到目标轨道末尾。",
    },
    CommandMeta {
        id: "source.patch_video",
        label_en: "Cycle video target track",
        label_zh: "切换视频目标轨道",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: false,
        description_en: "Choose which track video insert/overwrite edits land on.",
        description_zh: "选择视频插入/覆盖编辑落入的轨道。",
    },
    CommandMeta {
        id: "source.patch_audio",
        label_en: "Cycle audio target track",
        label_zh: "切换音频目标轨道",
        category_en: "Source",
        category_zh: "源监视器",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: false,
        description_en: "Choose which track audio insert/overwrite edits land on.",
        description_zh: "选择音频插入/覆盖编辑落入的轨道。",
    },
    CommandMeta {
        id: "tool.selection",
        label_en: "Selection tool",
        label_zh: "选择工具",
        category_en: "Tools",
        category_zh: "工具",
        default_shortcut: Some("V"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Select, move and edge-trim clips.",
        description_zh: "选择、移动并拖边修剪片段。",
    },
    CommandMeta {
        id: "tool.roll",
        label_en: "Rolling edit tool",
        label_zh: "滚动编辑工具",
        category_en: "Tools",
        category_zh: "工具",
        default_shortcut: Some("N"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Drag an edit point: left tail and right head move together.",
        description_zh: "拖动剪辑点：左片段尾与右片段头一起移动。",
    },
    CommandMeta {
        id: "tool.slip",
        label_en: "Slip tool",
        label_zh: "滑移工具",
        category_en: "Tools",
        category_zh: "工具",
        default_shortcut: Some("Y"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Drag a clip to slip its source window; placement unchanged.",
        description_zh: "拖动片段滑移其源窗口，位置不变。",
    },
    CommandMeta {
        id: "tool.slide",
        label_en: "Slide tool",
        label_zh: "滑动工具",
        category_en: "Tools",
        category_zh: "工具",
        default_shortcut: Some("U"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Drag a clip along the track; neighbours' facing edges follow.",
        description_zh: "沿轨道拖动片段，相邻片段的相对边跟随。",
    },
    CommandMeta {
        id: "tool.rate_stretch",
        label_en: "Rate stretch tool",
        label_zh: "速率伸缩工具",
        category_en: "Tools",
        category_zh: "工具",
        default_shortcut: Some("R"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Drag a clip edge to change duration and speed together, source span preserved.",
        description_zh: "拖动片段边缘同时改变时长与速度，源跨度不变。",
    },
    CommandMeta {
        id: "track.toggle_lock",
        label_en: "Lock / unlock track",
        label_zh: "锁定 / 解锁轨道",
        category_en: "Tracks",
        category_zh: "轨道",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: false,
        description_en: "Locked tracks reject clip edits explicitly.",
        description_zh: "锁定轨道明确拒绝片段编辑。",
    },
    CommandMeta {
        id: "track.toggle_sync_lock",
        label_en: "Sync-lock track",
        label_zh: "同步锁定轨道",
        category_en: "Tracks",
        category_zh: "轨道",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: false,
        description_en: "Sync-locked tracks shift with insert/extract edits.",
        description_zh: "同步锁定轨道随插入/抽取编辑一起移动。",
    },
    CommandMeta {
        id: "playback.play_pause",
        label_en: "Play / pause",
        label_zh: "播放 / 暂停",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("Space"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Toggle playback.",
        description_zh: "切换播放/暂停。",
    },
    CommandMeta {
        id: "playback.shuttle_reverse",
        label_en: "Shuttle reverse",
        label_zh: "穿梭倒放",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("J"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Shuttle in reverse; repeat to speed up.",
        description_zh: "倒放穿梭，连按加速。",
    },
    CommandMeta {
        id: "playback.shuttle_stop",
        label_en: "Shuttle stop",
        label_zh: "穿梭停止",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("K"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Stop shuttle playback.",
        description_zh: "停止穿梭播放。",
    },
    CommandMeta {
        id: "playback.shuttle_forward",
        label_en: "Shuttle forward",
        label_zh: "穿梭前进",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("L"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Shuttle forward; repeat to speed up.",
        description_zh: "前进穿梭，连按加速。",
    },
    CommandMeta {
        id: "playback.jump_start",
        label_en: "Playhead to start",
        label_zh: "播放头到开头",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("Home"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Move the playhead to the timeline start.",
        description_zh: "将播放头移到时间线开头。",
    },
    CommandMeta {
        id: "playback.jump_end",
        label_en: "Playhead to end",
        label_zh: "播放头到结尾",
        category_en: "Playback",
        category_zh: "播放",
        default_shortcut: Some("End"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Move the playhead to the timeline end.",
        description_zh: "将播放头移到时间线结尾。",
    },
    CommandMeta {
        id: "marker.add",
        label_en: "Add marker at playhead",
        label_zh: "在播放头添加标记",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: Some("M"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("marker_add"),
        bindable: true,
        description_en: "Add a sequence marker at the playhead.",
        description_zh: "在播放头添加序列标记。",
    },
    CommandMeta {
        id: "marker.next",
        label_en: "Next marker",
        label_zh: "下一个标记",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: Some("Shift+M"),
        also_shortcut: None,
        requirement: Requirement::HasMarkers,
        mcp_tool: None,
        bindable: true,
        description_en: "Jump to the next marker.",
        description_zh: "跳到下一个标记。",
    },
    CommandMeta {
        id: "marker.prev",
        label_en: "Previous marker",
        label_zh: "上一个标记",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: Some("Ctrl+Shift+M"),
        also_shortcut: None,
        requirement: Requirement::HasMarkers,
        mcp_tool: None,
        bindable: true,
        description_en: "Jump to the previous marker.",
        description_zh: "跳到上一个标记。",
    },
    CommandMeta {
        id: "marker.list",
        label_en: "Markers panel",
        label_zh: "标记面板",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("marker_list"),
        bindable: true,
        description_en: "List sequence markers.",
        description_zh: "列出序列标记。",
    },
    CommandMeta {
        id: "marker.update",
        label_en: "Update marker",
        label_zh: "更新标记",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("marker_update"),
        bindable: false,
        description_en: "Update a marker name, time, duration or color.",
        description_zh: "更新标记名称、时间、时长或颜色。",
    },
    CommandMeta {
        id: "marker.delete",
        label_en: "Delete marker",
        label_zh: "删除标记",
        category_en: "Markers",
        category_zh: "标记",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("marker_delete"),
        bindable: false,
        description_en: "Delete a sequence marker.",
        description_zh: "删除序列标记。",
    },
    CommandMeta {
        id: "history.panel",
        label_en: "History panel",
        label_zh: "历史面板",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Show the undo history and jump to any step.",
        description_zh: "显示撤销历史并跳到任意步。",
    },
    CommandMeta {
        id: "view.toggle_snap",
        label_en: "Toggle snapping",
        label_zh: "切换吸附",
        category_en: "View",
        category_zh: "视图",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Toggle timeline snapping.",
        description_zh: "切换时间线吸附。",
    },
    CommandMeta {
        id: "view.zoom_in",
        label_en: "Zoom in timeline",
        label_zh: "放大时间线",
        category_en: "View",
        category_zh: "视图",
        default_shortcut: Some("Ctrl+="),
        also_shortcut: Some("Ctrl++"),
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Zoom the timeline in.",
        description_zh: "放大时间线。",
    },
    CommandMeta {
        id: "view.zoom_out",
        label_en: "Zoom out timeline",
        label_zh: "缩小时间线",
        category_en: "View",
        category_zh: "视图",
        default_shortcut: Some("Ctrl+-"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Zoom the timeline out.",
        description_zh: "缩小时间线。",
    },
    CommandMeta {
        id: "view.fit",
        label_en: "Fit timeline",
        label_zh: "适应时间线宽度",
        category_en: "View",
        category_zh: "视图",
        // Was Ctrl+0 until the home page took it for
        // file.home; Shift+Z is Premiere's fit shortcut.
        default_shortcut: Some("Shift+Z"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Fit the whole timeline in the viewport.",
        description_zh: "让整条时间线适应视口宽度。",
    },
    CommandMeta {
        id: "workspace.editing",
        label_en: "Editing workspace",
        label_zh: "剪辑工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+1"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Editing workspace.",
        description_zh: "切换到剪辑工作区。",
    },
    CommandMeta {
        id: "workspace.assembly",
        label_en: "Assembly workspace",
        label_zh: "组装工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+2"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Assembly workspace.",
        description_zh: "切换到组装工作区。",
    },
    CommandMeta {
        id: "workspace.color",
        label_en: "Color workspace",
        label_zh: "调色工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+3"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Color workspace.",
        description_zh: "切换到调色工作区。",
    },
    CommandMeta {
        id: "workspace.effects",
        label_en: "Effects workspace",
        label_zh: "效果工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+4"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Effects workspace.",
        description_zh: "切换到效果工作区。",
    },
    CommandMeta {
        id: "workspace.audio",
        label_en: "Audio workspace",
        label_zh: "音频工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+5"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Audio workspace.",
        description_zh: "切换到音频工作区。",
    },
    CommandMeta {
        id: "workspace.subtitles",
        label_en: "Subtitles workspace",
        label_zh: "字幕工作区",
        category_en: "Workspace",
        category_zh: "工作区",
        default_shortcut: Some("Ctrl+6"),
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: None,
        bindable: true,
        description_en: "Switch to the Subtitles workspace.",
        description_zh: "切换到字幕工作区。",
    },
    CommandMeta {
        id: "project.info",
        label_en: "Project info",
        label_zh: "工程信息",
        category_en: "File",
        category_zh: "文件",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("project_info"),
        bindable: false,
        description_en: "Summarize the open project.",
        description_zh: "汇总当前工程信息。",
    },
    CommandMeta {
        id: "media.list",
        label_en: "List media library",
        label_zh: "列出素材库",
        category_en: "Media",
        category_zh: "素材",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("media_list"),
        bindable: false,
        description_en: "List media-library items.",
        description_zh: "列出素材库条目。",
    },
    CommandMeta {
        id: "media.add_clip",
        label_en: "Add media clip",
        label_zh: "添加素材片段",
        category_en: "Media",
        category_zh: "素材",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("media_add_clip"),
        bindable: false,
        description_en: "Place a library item on the timeline.",
        description_zh: "将素材库条目放到时间线。",
    },
    CommandMeta {
        id: "timeline.snapshot",
        label_en: "Timeline snapshot",
        label_zh: "时间线快照",
        category_en: "Timeline",
        category_zh: "时间线",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("timeline_snapshot"),
        bindable: false,
        description_en: "Structured snapshot of the active timeline.",
        description_zh: "活动时间线的结构化快照。",
    },
    CommandMeta {
        id: "track.add",
        label_en: "Add track",
        label_zh: "添加轨道",
        category_en: "Timeline",
        category_zh: "时间线",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("track_add"),
        bindable: false,
        description_en: "Add an empty track.",
        description_zh: "添加空轨道。",
    },
    CommandMeta {
        id: "clip.move",
        label_en: "Move clip",
        label_zh: "移动片段",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("clip_move"),
        bindable: false,
        description_en: "Move a clip to a new start time or track.",
        description_zh: "将片段移到新时间或轨道。",
    },
    CommandMeta {
        id: "clip.trim",
        label_en: "Trim clip",
        label_zh: "裁剪片段",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("clip_trim"),
        bindable: false,
        description_en: "Trim a clip head or tail.",
        description_zh: "裁剪片段头部或尾部。",
    },
    CommandMeta {
        id: "clip.set_opacity",
        label_en: "Set clip opacity",
        label_zh: "设置片段不透明度",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("clip_set_opacity"),
        bindable: false,
        description_en: "Set a clip opacity.",
        description_zh: "设置片段不透明度。",
    },
    CommandMeta {
        id: "clip.set_speed",
        label_en: "Set clip speed",
        label_zh: "设置片段速度",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("clip_set_speed"),
        bindable: false,
        description_en: "Set a clip playback speed.",
        description_zh: "设置片段播放速度。",
    },
    CommandMeta {
        id: "text.update",
        label_en: "Update title/subtitle text",
        label_zh: "更新标题/字幕文本",
        category_en: "Edit",
        category_zh: "编辑",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("text_update"),
        bindable: false,
        description_en: "Update title or subtitle text and style.",
        description_zh: "更新标题或字幕文本与样式。",
    },
    CommandMeta {
        id: "ai.models_status",
        label_en: "AI models status",
        label_zh: "AI 模型状态",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("ai_models_status"),
        bindable: false,
        description_en: "Report local AI model availability.",
        description_zh: "报告本地 AI 模型可用状态。",
    },
    CommandMeta {
        id: "ai.auto_captions",
        label_en: "Auto captions (AI)",
        label_zh: "自动字幕（AI）",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("ai_auto_captions"),
        bindable: true,
        description_en: "Generate captions with the local speech model.",
        description_zh: "用本地语音模型生成字幕。",
    },
    CommandMeta {
        id: "ai.tts_voiceover",
        label_en: "Voiceover (AI)",
        label_zh: "AI 配音",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::Always,
        mcp_tool: Some("ai_tts_voiceover"),
        bindable: true,
        description_en: "Synthesize a voiceover clip locally.",
        description_zh: "本地合成配音片段。",
    },
    CommandMeta {
        id: "ai.denoise_clip",
        label_en: "Denoise clip (AI)",
        label_zh: "AI 降噪",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("ai_denoise_clip"),
        bindable: true,
        description_en: "Denoise the selected clip locally.",
        description_zh: "本地对选中片段降噪。",
    },
    CommandMeta {
        id: "ai.separate_clip",
        label_en: "Separate vocals (AI)",
        label_zh: "人声/伴奏分离（AI）",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("ai_separate_clip"),
        bindable: true,
        description_en: "Separate the selected clip into vocals and accompaniment locally.",
        description_zh: "本地把选中片段分离为人声与伴奏。",
    },
    CommandMeta {
        id: "ai.remove_background",
        label_en: "Remove background (AI)",
        label_zh: "AI 抠图",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("ai_remove_background"),
        bindable: true,
        description_en: "Remove the selected clip background locally.",
        description_zh: "本地去除选中片段背景。",
    },
    CommandMeta {
        id: "ai.upscale_clip",
        label_en: "Upscale clip (AI)",
        label_zh: "AI 超分",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("ai_upscale_clip"),
        bindable: true,
        description_en: "Upscale the selected clip locally.",
        description_zh: "本地对选中片段超分。",
    },
    CommandMeta {
        id: "ai.stabilize_clip",
        label_en: "Stabilize clip",
        label_zh: "视频稳定",
        category_en: "AI",
        category_zh: "AI",
        default_shortcut: None,
        also_shortcut: None,
        requirement: Requirement::HasSelection,
        mcp_tool: Some("ai_stabilize_clip"),
        bindable: true,
        description_en: "Stabilize the selected clip.",
        description_zh: "稳定选中片段画面。",
    },
];

/// Look a command up by stable id.
pub fn command(id: &str) -> Option<&'static CommandMeta> {
    COMMANDS.iter().find(|meta| meta.id == id)
}

/// Look a command up by its MCP tool name.
pub fn command_for_mcp_tool(tool: &str) -> Option<&'static CommandMeta> {
    COMMANDS.iter().find(|meta| meta.mcp_tool == Some(tool))
}

/// Commands the shortcut editor lists (GUI-dispatchable).
pub fn bindable_commands() -> impl Iterator<Item = &'static CommandMeta> {
    COMMANDS.iter().filter(|meta| meta.bindable)
}

/// A keyboard shortcut: modifiers plus one canonical key name
/// (`S`, `Space`, `Delete`, `,`, `F5`, …).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Shortcut {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: String,
}

/// Canonical key name for raw key text from the GUI event
/// layer: `" "` -> `Space`, single letters upper-cased,
/// known special keys title-cased. Returns `None` for text
/// that cannot be a shortcut key (empty, modifier alone).
pub fn canonical_key(raw: &str) -> Option<String> {
    if raw == " " {
        return Some("Space".to_string());
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let special = match lower.as_str() {
        "space" => Some("Space"),
        "delete" | "del" => Some("Delete"),
        "backspace" => Some("Backspace"),
        "escape" | "esc" => Some("Escape"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" | "page_up" => Some("PageUp"),
        "pagedown" | "page_down" => Some("PageDown"),
        "left" | "arrowleft" => Some("Left"),
        "right" | "arrowright" => Some("Right"),
        "up" | "arrowup" => Some("Up"),
        "down" | "arrowdown" => Some("Down"),
        "tab" => Some("Tab"),
        "return" | "enter" => Some("Return"),
        "insert" => Some("Insert"),
        "control" | "ctrl" | "shift" | "alt" | "meta" | "super" => return None,
        _ => None,
    };
    if let Some(name) = special {
        return Some(name.to_string());
    }
    if lower.len() >= 2 && lower.starts_with('f') && lower[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!("F{}", &lower[1..]));
    }
    let mut chars = raw.chars();
    match (chars.next(), chars.next()) {
        (Some(only), None) => Some(only.to_ascii_uppercase().to_string()),
        _ => None,
    }
}

impl Shortcut {
    pub fn new(ctrl: bool, shift: bool, alt: bool, raw_key: &str) -> Option<Shortcut> {
        canonical_key(raw_key).map(|key| Shortcut {
            ctrl,
            shift,
            alt,
            key,
        })
    }

    /// Parse canonical text (`Ctrl+Shift+M`, `Space`, `,`).
    /// `+` itself is a key: `Ctrl++` parses as Ctrl plus `+`.
    pub fn parse(text: &str) -> Result<Shortcut, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("empty shortcut".to_string());
        }
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut parts: Vec<&str> = text.split('+').collect();
        // Trailing empty part means the key itself is `+`.
        let key_part = if parts.last() == Some(&"") && parts.len() > 1 {
            parts.pop();
            parts.pop(); // the separator before the `+` key
            "+"
        } else {
            parts.pop().unwrap_or("")
        };
        for part in parts {
            match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => {
                    if ctrl {
                        return Err(format!("duplicate modifier in '{text}'"));
                    }
                    ctrl = true;
                }
                "shift" => {
                    if shift {
                        return Err(format!("duplicate modifier in '{text}'"));
                    }
                    shift = true;
                }
                "alt" => {
                    if alt {
                        return Err(format!("duplicate modifier in '{text}'"));
                    }
                    alt = true;
                }
                other => return Err(format!("unknown modifier '{other}' in '{text}'")),
            }
        }
        Shortcut::new(ctrl, shift, alt, key_part)
            .ok_or_else(|| format!("invalid key in shortcut '{text}'"))
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        parts.push(&self.key);
        write!(f, "{}", parts.join("+"))
    }
}

/// A rebind attempt collided with another command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConflict {
    pub shortcut: Shortcut,
    /// Id of the command already using the shortcut.
    pub other_id: &'static str,
}

impl fmt::Display for ShortcutConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "shortcut {} is already used by {}",
            self.shortcut, self.other_id
        )
    }
}

impl std::error::Error for ShortcutConflict {}

/// User keymap: per-command overrides over registry defaults.
/// An override of `None` unbinds the command. Persisted as
/// `shortcut.<id>=<text|none>` lines in the preferences file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keymap {
    overrides: BTreeMap<String, Option<Shortcut>>,
}

impl Keymap {
    pub fn new() -> Keymap {
        Keymap::default()
    }

    /// Effective binding for a command (override wins).
    pub fn effective(&self, id: &str) -> Option<Shortcut> {
        if let Some(overridden) = self.overrides.get(id) {
            return overridden.clone();
        }
        command(id).and_then(|meta| meta.default_binding())
    }

    pub fn is_overridden(&self, id: &str) -> bool {
        self.overrides.contains_key(id)
    }

    pub fn override_count(&self) -> usize {
        self.overrides.len()
    }

    /// Command triggered by a key press, if any. Aliases match
    /// too, but only while the command keeps its default
    /// binding (rebinding replaces the whole binding).
    pub fn lookup(&self, pressed: &Shortcut) -> Option<&'static CommandMeta> {
        for meta in bindable_commands() {
            if self.effective(meta.id).as_ref() == Some(pressed) {
                return Some(meta);
            }
            if !self.is_overridden(meta.id) && meta.alias_binding().as_ref() == Some(pressed) {
                return Some(meta);
            }
        }
        None
    }

    /// Rebind (or unbind with `None`) a command. Fails with
    /// the conflicting command when another command already
    /// uses the shortcut (default, override or alias); the
    /// keymap is unchanged on failure. Rebinding to the
    /// registry default clears the override.
    pub fn rebind(&mut self, id: &str, binding: Option<Shortcut>) -> Result<(), ShortcutConflict> {
        let Some(meta) = command(id) else {
            return Ok(());
        };
        if let Some(shortcut) = &binding {
            for other in bindable_commands() {
                if other.id == id {
                    continue;
                }
                let clash = self.effective(other.id).as_ref() == Some(shortcut)
                    || (!self.is_overridden(other.id)
                        && other.alias_binding().as_ref() == Some(shortcut));
                if clash {
                    return Err(ShortcutConflict {
                        shortcut: shortcut.clone(),
                        other_id: other.id,
                    });
                }
            }
        }
        if binding == meta.default_binding() {
            self.overrides.remove(id);
        } else {
            self.overrides.insert(id.to_string(), binding);
        }
        Ok(())
    }

    /// Drop every override (restore defaults).
    pub fn reset(&mut self) {
        self.overrides.clear();
    }

    /// `shortcut.<id>=...` lines for the preferences file.
    pub fn to_pref_lines(&self) -> Vec<String> {
        self.overrides
            .iter()
            .map(|(id, binding)| match binding {
                Some(shortcut) => format!("shortcut.{id}={shortcut}"),
                None => format!("shortcut.{id}=none"),
            })
            .collect()
    }

    /// Parse overrides from preferences-file text. Unknown
    /// ids, unbindable commands and malformed values are
    /// ignored (a hand-edited file must not break startup);
    /// conflicting later lines are skipped, first wins.
    pub fn from_pref_text(text: &str) -> Keymap {
        let mut keymap = Keymap::new();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            let Some(id) = key.trim().strip_prefix("shortcut.") else {
                continue;
            };
            let Some(meta) = command(id) else { continue };
            if !meta.bindable {
                continue;
            }
            let value = value.trim();
            let binding = if value.eq_ignore_ascii_case("none") {
                None
            } else {
                match Shortcut::parse(value) {
                    Ok(shortcut) => Some(shortcut),
                    Err(_) => continue,
                }
            };
            let _ = keymap.rebind(id, binding);
        }
        keymap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_ids_labels_and_mcp_tools_are_unique_and_complete() {
        let mut ids = HashSet::new();
        let mut tools = HashSet::new();
        for meta in COMMANDS {
            assert!(ids.insert(meta.id), "duplicate id {}", meta.id);
            assert!(
                !meta.label_en.is_empty() && !meta.label_zh.is_empty(),
                "{}",
                meta.id
            );
            assert!(
                !meta.description_en.is_empty() && !meta.description_zh.is_empty(),
                "{}",
                meta.id
            );
            assert!(!meta.category_en.is_empty() && !meta.category_zh.is_empty());
            if let Some(tool) = meta.mcp_tool {
                assert!(tools.insert(tool), "duplicate mcp tool {tool}");
                assert_eq!(command_for_mcp_tool(tool).unwrap().id, meta.id);
            }
            assert_eq!(command(meta.id).unwrap().id, meta.id);
            // Defaults and aliases must parse and round-trip.
            for text in [meta.default_shortcut, meta.also_shortcut]
                .into_iter()
                .flatten()
            {
                let parsed = Shortcut::parse(text).unwrap();
                assert_eq!(parsed.to_string(), text, "{}", meta.id);
            }
        }
        assert!(command("no.such").is_none());
        assert!(command_for_mcp_tool("no_such").is_none());
        assert!(bindable_commands().count() >= 40);
    }

    #[test]
    fn default_shortcuts_do_not_conflict() {
        let mut seen: Vec<(Shortcut, &str)> = Vec::new();
        for meta in bindable_commands() {
            for binding in [meta.default_binding(), meta.alias_binding()]
                .into_iter()
                .flatten()
            {
                for (other, other_id) in &seen {
                    assert_ne!(
                        &binding, other,
                        "{} conflicts with {other_id} on {binding}",
                        meta.id
                    );
                }
                seen.push((binding, meta.id));
            }
        }
    }

    #[test]
    fn shortcut_parse_and_canonical_keys() {
        assert_eq!(
            Shortcut::parse("Ctrl+Shift+M").unwrap().to_string(),
            "Ctrl+Shift+M"
        );
        assert_eq!(Shortcut::parse("ctrl+m").unwrap().to_string(), "Ctrl+M");
        assert_eq!(Shortcut::parse("Space").unwrap().key, "Space");
        assert_eq!(Shortcut::parse(",").unwrap().key, ",");
        assert_eq!(Shortcut::parse("Ctrl++").unwrap().to_string(), "Ctrl++");
        assert_eq!(Shortcut::parse("Ctrl+,").unwrap().to_string(), "Ctrl+,");
        assert!(Shortcut::parse("").is_err());
        assert!(Shortcut::parse("Meta+S").is_err());
        assert!(Shortcut::parse("Ctrl+Ctrl+S").is_err());
        assert!(Shortcut::parse("Ctrl+Shift").is_err());
        assert_eq!(canonical_key(" ").as_deref(), Some("Space"));
        assert_eq!(canonical_key("s").as_deref(), Some("S"));
        assert_eq!(canonical_key("Delete").as_deref(), Some("Delete"));
        assert_eq!(canonical_key("esc").as_deref(), Some("Escape"));
        assert_eq!(canonical_key("F5").as_deref(), Some("F5"));
        assert_eq!(canonical_key("Shift"), None);
        assert_eq!(canonical_key(""), None);
        assert_eq!(canonical_key("ab"), None);
        assert_eq!(
            Shortcut::new(false, true, false, "m").unwrap().to_string(),
            "Shift+M"
        );
        assert!(Shortcut::new(false, false, false, "Shift").is_none());
    }

    #[test]
    fn enabled_reasons_are_bilingual() {
        let empty = CommandContext::default();
        assert_eq!(
            command("edit.undo").unwrap().disabled_reason(&empty),
            Some(DisabledReason::NothingToUndo)
        );
        assert_eq!(
            command("edit.redo").unwrap().disabled_reason(&empty),
            Some(DisabledReason::NothingToRedo)
        );
        assert_eq!(
            command("edit.split").unwrap().disabled_reason(&empty),
            Some(DisabledReason::NoClipSelected)
        );
        assert_eq!(
            command("marker.next").unwrap().disabled_reason(&empty),
            Some(DisabledReason::NoMarkers)
        );
        let busy = CommandContext {
            exporting: true,
            ..empty
        };
        assert_eq!(
            command("file.export_video").unwrap().disabled_reason(&busy),
            Some(DisabledReason::ExportRunning)
        );
        let ready = CommandContext {
            can_undo: true,
            can_redo: true,
            has_selection: true,
            has_markers: true,
            has_source: true,
            exporting: false,
        };
        for meta in COMMANDS {
            assert!(meta.is_enabled(&ready), "{}", meta.id);
        }
        for reason in [
            DisabledReason::NothingToUndo,
            DisabledReason::NothingToRedo,
            DisabledReason::NoClipSelected,
            DisabledReason::NoMarkers,
            DisabledReason::ExportRunning,
        ] {
            assert!(!reason.text(UiLang::En).is_empty());
            assert!(!reason.text(UiLang::Zh).is_empty());
        }
    }

    #[test]
    fn keymap_rebind_conflict_unbind_reset_and_persistence() {
        let mut keymap = Keymap::new();
        let s = Shortcut::parse("S").unwrap();
        assert_eq!(keymap.lookup(&s).unwrap().id, "edit.split");
        // Alias matches while default binding stands.
        let backspace = Shortcut::parse("Backspace").unwrap();
        assert_eq!(keymap.lookup(&backspace).unwrap().id, "edit.delete");
        // Conflict with another default: rejected, unchanged.
        let err = keymap
            .rebind("edit.split", Some(Shortcut::parse("M").unwrap()))
            .unwrap_err();
        assert_eq!(err.other_id, "marker.add");
        assert!(err.to_string().contains("marker.add"));
        assert_eq!(keymap.effective("edit.split"), Some(s.clone()));
        // Conflict with an alias is also rejected.
        let err = keymap
            .rebind("edit.split", Some(Shortcut::parse("Ctrl+Shift+Z").unwrap()))
            .unwrap_err();
        assert_eq!(err.other_id, "edit.redo");
        // Successful rebind frees the old key; alias of a
        // rebound command no longer fires.
        keymap
            .rebind("edit.split", Some(Shortcut::parse("Ctrl+B").unwrap()))
            .unwrap();
        assert!(keymap.lookup(&s).is_none());
        assert_eq!(
            keymap
                .lookup(&Shortcut::parse("Ctrl+B").unwrap())
                .unwrap()
                .id,
            "edit.split"
        );
        keymap
            .rebind("edit.delete", Some(Shortcut::parse("Ctrl+D").unwrap()))
            .unwrap();
        assert!(keymap.lookup(&backspace).is_none());
        // Unbind.
        keymap.rebind("marker.add", None).unwrap();
        assert_eq!(keymap.effective("marker.add"), None);
        assert!(keymap.is_overridden("marker.add"));
        // Unknown id is a no-op.
        keymap.rebind("no.such", Some(s.clone())).unwrap();
        // Persistence round-trip.
        let lines = keymap.to_pref_lines();
        assert!(lines.iter().any(|l| l == "shortcut.edit.split=Ctrl+B"));
        assert!(lines.iter().any(|l| l == "shortcut.marker.add=none"));
        let text = format!("language=zh\n{}\nshortcut.bogus=X\nshortcut.edit.split=Meta+Q\nshortcut.media.list=Ctrl+L\n", lines.join("\n"));
        let loaded = Keymap::from_pref_text(&text);
        assert_eq!(loaded, keymap);
        // Rebinding back to the default clears the override.
        let mut keymap = loaded;
        keymap.rebind("edit.split", Some(s)).unwrap();
        assert!(!keymap.is_overridden("edit.split"));
        // Reset restores everything.
        keymap.reset();
        assert_eq!(keymap.override_count(), 0);
        assert_eq!(
            keymap.lookup(&Shortcut::parse("M").unwrap()).unwrap().id,
            "marker.add"
        );
    }

    #[test]
    fn tooltip_carries_label_shortcut_and_reason() {
        let keymap = Keymap::new();
        let empty = CommandContext::default();
        let undo = command("edit.undo").unwrap();
        assert_eq!(
            undo.tooltip(UiLang::En, &keymap, &empty),
            "Undo (Ctrl+Z) — Nothing to undo"
        );
        assert_eq!(
            undo.tooltip(UiLang::Zh, &keymap, &empty),
            "撤销 (Ctrl+Z) — 没有可撤销的操作"
        );
        let ready = CommandContext {
            can_undo: true,
            ..empty
        };
        assert_eq!(undo.tooltip(UiLang::En, &keymap, &ready), "Undo (Ctrl+Z)");
        assert_eq!(undo.label(UiLang::Zh), "撤销");
        assert_eq!(undo.category(UiLang::En), "Edit");
        assert_eq!(undo.category(UiLang::Zh), "编辑");
        assert!(!undo.description(UiLang::Zh).is_empty());
    }
}
