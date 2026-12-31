//! 零业务耦合的基础 UI 组件库与设计系统导出。
#![allow(dead_code)]

pub mod actions;
pub mod anim;
pub mod assets;
pub mod button;
pub mod caret;
pub mod clipboard;
pub mod divider;
pub mod external_drag;
pub mod field;
pub mod file_dialog;
pub mod icon_button;
pub mod icons;
pub(crate) mod inline_code;
pub mod list_row;
pub mod menu;
pub mod modal;
pub mod ole_drop;
pub mod popover;
pub mod resize_handle;
pub mod safe_text;
pub mod section_header;
pub mod segmented;
pub mod setting_row;
pub mod shortcuts;
pub mod smooth_scroll;
pub mod switch;
pub mod table;
pub mod theme;
pub mod tooltip;

pub use button::{Button, ButtonSize, ButtonVariant};
pub use divider::Divider;
pub use field::{Field, bind_submit_cancel};
pub use icon_button::{IconButton, IconButtonSize, toggle_window_maximize};
pub use list_row::{ListRow, SplitFilename};
pub use menu::{Backdrop, DropdownOption, MenuItem, MenuSurface, SUBMENU_GAP};
pub use modal::Modal;
pub use popover::{DeferredPopoverPin, PopoverAlign, PopoverPlacement, elevate_layer};
pub use resize_handle::{DragGrip, GripOrientation, ResizeHandle};
pub use safe_text::{SafeText, safe_wrap_lines};
pub use section_header::EmptyState;
pub use segmented::{SegmentedControl, SegmentedOption};
pub use setting_row::{ActionRow, PathPickRow, SelectRow, SettingCard, SettingPage, SwitchRow};
pub use shortcuts::{ActiveShortcuts, AppShortcuts};
pub use smooth_scroll::{
    HorizontalScrollbarState, SmoothScrollHandle, SmoothScroller, VerticalScrollbarStyle,
    WheelOutcome, capture_scroll_wheel, external_horizontal_scrollbar,
    render_horizontal_edge_fades, smooth_scroll_box,
};
pub use switch::ToggleSwitch;
pub use table::{
    TABLE_SCROLLBAR_TOTAL_H, TableFrame, TableScrollSpec, TableSpannedCell, TableSpannedGrid,
    TableStyle, TableVAlign, table_cell_container, table_row_container,
};
pub use tooltip::{
    attach_anchored_tooltip, attach_anchored_tooltip_right_when, dismiss_tooltip,
    render_active_tooltip, tooltip_text,
};
