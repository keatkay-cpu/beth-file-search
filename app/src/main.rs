//! Beth's file search — offline eframe desktop GUI.
//!
//! Loads `~/beth-file-index.jsonl` and `~/beth-content-index.jsonl`, runs
//! the same ranking logic as `search.py` (see `beth-search-core`), and
//! lets the owner open the folder containing a result. No network calls,
//! no LLM calls — this is a pure local search tool.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use beth_search_core::{
    content_map, default_index_paths, display_folder, human_size, load_content_index,
    load_file_index, parse_ext_filter, parse_terms, search, ContentRow, FileRow, Hit, MatchKind,
    SearchOptions,
};
use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Beth's File Search",
        options,
        Box::new(|cc| Ok(Box::new(SearchApp::new(cc)))),
    )
}

struct SearchApp {
    file_index_path: String,
    content_index_path: String,
    query: String,
    ext_filter: String,
    days: String,
    use_content: bool,
    recent: bool,
    limit: String,
    files: Vec<FileRow>,
    content: HashMap<String, String>,
    results: Vec<Hit>,
    status: String,
    last_opened_error: Option<String>,
}

impl SearchApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (file_index, content_index) = default_index_paths();
        let mut app = Self {
            file_index_path: file_index.to_string_lossy().into_owned(),
            content_index_path: content_index.to_string_lossy().into_owned(),
            query: String::new(),
            ext_filter: String::new(),
            days: String::new(),
            use_content: false,
            recent: false,
            limit: "20".to_string(),
            files: Vec::new(),
            content: HashMap::new(),
            results: Vec::new(),
            status: String::new(),
            last_opened_error: None,
        };
        app.reload_indexes();
        app
    }

    fn reload_indexes(&mut self) {
        let file_path = PathBuf::from(&self.file_index_path);
        let content_path = PathBuf::from(&self.content_index_path);

        match load_file_index(&file_path) {
            Ok(rows) => self.files = rows,
            Err(e) => {
                self.files = Vec::new();
                self.status = format!("Could not read {}: {e}", file_path.display());
                return;
            }
        }

        let content_rows: Vec<ContentRow> = load_content_index(&content_path).unwrap_or_default();
        self.content = content_map(&content_rows);

        if self.files.is_empty() {
            self.status = format!(
                "No index at {}. Rebuild with index_files.py.",
                file_path.display()
            );
        } else {
            self.status = format!(
                "Loaded {} files, {} with extracted content.",
                self.files.len(),
                self.content.len()
            );
        }
    }

    fn run_search(&mut self) {
        let terms = parse_terms(&self.query);
        if terms.is_empty() && !self.recent {
            self.status = "Enter search terms, or tick \"Recent\".".to_string();
            self.results.clear();
            return;
        }

        let days = self.days.trim().parse::<i64>().ok().filter(|d| *d > 0);
        let limit = self.limit.trim().parse::<usize>().unwrap_or(20).max(1);

        let opts = SearchOptions {
            terms,
            extensions: parse_ext_filter(&self.ext_filter),
            days,
            use_content: self.use_content,
            recent: self.recent,
            limit,
        };

        self.results = search(&self.files, &self.content, &opts);
        self.status = if self.results.is_empty() {
            "No matches.".to_string()
        } else {
            format!("{} match(es).", self.results.len())
        };
    }

    fn open_containing_folder(&mut self, path: &str) {
        self.last_opened_error = match open_containing_folder(path) {
            Ok(()) => None,
            Err(e) => Some(format!("Could not open folder for {path}: {e}")),
        };
    }
}

#[cfg(target_os = "windows")]
fn open_containing_folder(path: &str) -> std::io::Result<()> {
    Command::new("explorer").arg("/select,").arg(path).spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_containing_folder(path: &str) -> std::io::Result<()> {
    Command::new("open").arg("-R").arg(path).spawn()?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_containing_folder(path: &str) -> std::io::Result<()> {
    let folder = Path::new(path).parent().unwrap_or_else(|| Path::new("."));
    Command::new("xdg-open").arg(folder).spawn()?;
    Ok(())
}

impl eframe::App for SearchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("indexes").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("File index:");
                ui.text_edit_singleline(&mut self.file_index_path);
            });
            ui.horizontal(|ui| {
                ui.label("Content index:");
                ui.text_edit_singleline(&mut self.content_index_path);
                if ui.button("Reload indexes").clicked() {
                    self.reload_indexes();
                }
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::top("query").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Search:");
                let resp = ui.text_edit_singleline(&mut self.query);
                let search_now =
                    resp.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Search").clicked() || search_now {
                    self.run_search();
                }
            });
            ui.horizontal(|ui| {
                ui.label("Extensions (.pdf,.docx):");
                ui.text_edit_singleline(&mut self.ext_filter);
                ui.label("Days:");
                ui.add(egui::TextEdit::singleline(&mut self.days).desired_width(50.0));
                ui.label("Limit:");
                ui.add(egui::TextEdit::singleline(&mut self.limit).desired_width(50.0));
                ui.checkbox(&mut self.use_content, "Search content");
                ui.checkbox(&mut self.recent, "Recent only");
            });
            ui.add_space(4.0);
            ui.label(&self.status);
            if let Some(err) = &self.last_opened_error {
                ui.colored_label(egui::Color32::RED, err);
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut to_open: Option<String> = None;
                for hit in &self.results {
                    let home = beth_search_core::user_home();
                    let folder = display_folder(&hit.row.path, Path::new(&home));
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            ui.strong(&hit.row.name);
                            ui.label(format!("[{}]", hit.score.label()));
                        });
                        ui.label(format!(
                            "{}  |  {}  |  {}  |  match: {}",
                            folder,
                            human_size(hit.row.size_bytes),
                            hit.row.modified.get(0..10).unwrap_or(&hit.row.modified),
                            hit.score.label(),
                        ));
                        if !hit.excerpt.is_empty() {
                            ui.label(format!("\"{}\"", hit.excerpt));
                        }
                        if ui.button("Open containing folder").clicked() {
                            to_open = Some(hit.row.path.clone());
                        }
                    });
                }
                if let Some(path) = to_open {
                    self.open_containing_folder(&path);
                }
                if self.results.is_empty() && !self.status.starts_with("Enter") {
                    ui.label("No results yet. Enter a query and press Search.");
                }
                let _ = MatchKind::Recent;
            });
        });
    }
}
