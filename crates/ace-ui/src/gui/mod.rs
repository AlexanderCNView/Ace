//! GPUI Kit desktop shell — faithful minimalist Sequel Ace layout & workflows.

mod confirm_actions;
pub mod connection_view;
pub mod console;
mod content_edit;
mod csv_import;
pub mod data_grid;
mod ddl_form;
mod ddl_messages;
pub mod design;
mod favorites;
pub mod field_editors;
pub mod loading;
pub mod modals;
mod open_url;
mod query_edit;
mod query_stash;
pub mod root;
pub mod runtime;
mod sa_theme;
mod session;
mod settings_actions;
pub mod shortcuts;
pub mod sql_complete;
pub mod sql_highlight;
pub mod state;
mod structure_ddl;
mod sync;
mod table_list_menu;
pub mod theme;
mod updater_watch;
mod widgets;
#[cfg(windows)]
mod window_tab_drag;
mod window_tabs;
pub mod workspace_view;

pub use root::run_gui;
