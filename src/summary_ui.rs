//! Age-of-Empires-II-inspired End-of-Campaign Summary screen:
//! Overview & Honours, Interactive Stacked-Area & Multi-Metric Timeline,
//! Military, Economy, Technology & Empire (with Epoch timestamps), and Chronicle.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use natural_frontiers::campaign::{Campaign, THEATERS};
use natural_frontiers::continuum::Era;
use natural_frontiers::summary::{
    compute_awards, compute_polity_score, format_duration, format_kd, CampaignOutcome, HistorySample, MilestoneKind, PolityScore,
    TimelineMilestone,
};
use natural_frontiers::tech::TechId;

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(
        ((r as u16 * a as u16 + 127) / 255) as u8,
        ((g as u16 * a as u16 + 127) / 255) as u8,
        ((b as u16 * a as u16 + 127) / 255) as u8,
        a,
    )
}

const MODAL_BG: Color32 = rgba(11, 16, 24, 246);
const WELL_BG: Color32 = rgba(8, 12, 19, 238);
const CARD_INNER_BG: Color32 = rgba(18, 25, 37, 224);
const PILL_BG: Color32 = rgba(22, 29, 43, 225);
const BRASS: Color32 = Color32::from_rgb(212, 178, 108);
const BRASS_BRIGHT: Color32 = Color32::from_rgb(245, 214, 126);
const BRASS_DIM: Color32 = rgba(186, 156, 98, 125);
const EDGE_DIM: Color32 = rgba(84, 100, 128, 115);
const TEXT_DIM: Color32 = Color32::from_rgb(146, 160, 182);
const TEXT_BODY: Color32 = Color32::from_rgb(220, 226, 236);
const TEXT_HEAD: Color32 = Color32::from_rgb(244, 234, 208);
const GOOD: Color32 = Color32::from_rgb(112, 220, 148);
const WARN: Color32 = Color32::from_rgb(248, 194, 84);
const BAD: Color32 = Color32::from_rgb(245, 112, 98);

fn c32(c: [f32; 3], a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (c[0].clamp(0.0, 1.0) * 255.0) as u8,
        (c[1].clamp(0.0, 1.0) * 255.0) as u8,
        (c[2].clamp(0.0, 1.0) * 255.0) as u8,
        (a.clamp(0.0, 1.0) * 255.0) as u8,
    )
}

fn lighten(c: [f32; 3], t: f32) -> [f32; 3] {
    [c[0] + (1.0 - c[0]) * t, c[1] + (1.0 - c[1]) * t, c[2] + (1.0 - c[2]) * t]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryTab {
    Overview,
    Timeline,
    Military,
    Economy,
    Technology,
    Chronicle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineMetric {
    TerritoryShare,
    Score,
    Land,
    Sea,
    Income,
    Military,
    Sites,
}

impl TimelineMetric {
    const ALL: [Self; 7] = [
        Self::TerritoryShare,
        Self::Score,
        Self::Land,
        Self::Sea,
        Self::Income,
        Self::Military,
        Self::Sites,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::TerritoryShare => "Territory Share",
            Self::Score => "Total Score",
            Self::Land => "Land Control",
            Self::Sea => "Sea Control",
            Self::Income => "Income / d",
            Self::Military => "Military",
            Self::Sites => "Cities & Ports",
        }
    }

    fn value(self, s: &HistorySample, pid: usize) -> f32 {
        let Some(p) = s.polities.get(pid) else { return 0.0 };
        match self {
            Self::TerritoryShare => p.land_mass + 0.30 * p.sea_mass,
            Self::Score => p.score as f32,
            Self::Land => p.land_mass,
            Self::Sea => p.sea_mass,
            Self::Income => p.income,
            Self::Military => p.soldiers_k + p.fleets as f32 * 4.0,
            Self::Sites => (p.cities + p.ports) as f32,
        }
    }

    fn fmt_val(self, v: f32) -> String {
        match self {
            Self::TerritoryShare => format!("{v:.1}%"),
            Self::Score => fmt_int(v.round() as u32),
            Self::Land | Self::Sea => format!("{v:.0}k"),
            Self::Income => format!("{v:.1}g/d"),
            Self::Military => format!("{v:.1}k"),
            Self::Sites => format!("{v:.0}"),
        }
    }

    fn fmt_axis(self, v: f32) -> String {
        match self {
            Self::TerritoryShare => format!("{v:.0}%"),
            Self::Score => fmt_int(v.round() as u32),
            Self::Land | Self::Sea => {
                if v >= 1000.0 {
                    format!("{:.1}M", v / 1000.0)
                } else {
                    format!("{v:.0}k")
                }
            }
            Self::Income => format!("{v:.0}g"),
            Self::Military => format!("{v:.0}k"),
            Self::Sites => format!("{v:.0}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChronicleFilter {
    AllMilestones,
    Conquests,
    Epochs,
    Diplomacy,
    EventLog,
}

impl ChronicleFilter {
    fn label(self) -> &'static str {
        match self {
            Self::AllMilestones => "Key Milestones",
            Self::Conquests => "Eliminations & Capitals",
            Self::Epochs => "Epochs",
            Self::Diplomacy => "Diplomacy",
            Self::EventLog => "Recent Log",
        }
    }

    fn matches(self, k: MilestoneKind) -> bool {
        match self {
            Self::AllMilestones => true,
            Self::Conquests => matches!(
                k,
                MilestoneKind::Elimination
                    | MilestoneKind::CapitalFall
                    | MilestoneKind::Revolt
                    | MilestoneKind::Supremacy
            ),
            Self::Epochs => matches!(k, MilestoneKind::EpochAdvance),
            Self::Diplomacy => matches!(
                k,
                MilestoneKind::WarDeclared | MilestoneKind::AllianceFormed | MilestoneKind::CoalitionFormed
            ),
            Self::EventLog => false,
        }
    }
}

/// Persistent UI state for the Campaign Summary modal.
pub struct SummaryUiState {
    pub open: bool,
    pub auto_opened_for_game_over: bool,
    pub tab: SummaryTab,
    pub metric: TimelineMetric,
    pub focused_polity: Option<usize>,
    pub chronicle_filter: ChronicleFilter,
    pub next_theater: &'static str,
}

impl Default for SummaryUiState {
    fn default() -> Self {
        Self {
            open: false,
            auto_opened_for_game_over: false,
            tab: SummaryTab::Overview,
            metric: TimelineMetric::TerritoryShare,
            focused_polity: None,
            chronicle_filter: ChronicleFilter::AllMilestones,
            next_theater: THEATERS[0],
        }
    }
}

impl SummaryUiState {
    pub fn reset_for_campaign(&mut self, theater: &str) {
        self.open = false;
        self.auto_opened_for_game_over = false;
        self.tab = SummaryTab::Overview;
        self.metric = TimelineMetric::TerritoryShare;
        self.focused_polity = None;
        self.chronicle_filter = ChronicleFilter::AllMilestones;
        self.next_theater = THEATERS.iter().copied().find(|t| *t == theater).unwrap_or(THEATERS[0]);
    }
}

/// Actions emitted by the Summary modal back to `App`.
pub enum SummaryAction {
    ReturnToMap,
    SaveArchive,
    StartNewCampaign(&'static str),
}

fn fmt_int(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn tab_pill(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).strong().color(if active { TEXT_HEAD } else { TEXT_DIM }))
            .fill(if active {
                Color32::from_rgba_unmultiplied(154, 124, 62, 130)
            } else {
                PILL_BG
            })
            .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM }))
            .rounding(egui::Rounding::same(5.0)),
    )
    .clicked()
}

fn sub_pill(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .small()
                .strong()
                .color(if active { TEXT_HEAD } else { TEXT_DIM }),
        )
        .fill(if active {
            Color32::from_rgba_unmultiplied(128, 102, 52, 130)
        } else {
            Color32::from_rgba_unmultiplied(18, 24, 36, 210)
        })
        .stroke(Stroke::new(1.0, if active { BRASS } else { EDGE_DIM }))
        .rounding(egui::Rounding::same(4.0)),
    )
    .clicked()
}

/// Render the full Age-of-Empires-II-style Campaign Summary overlay.
pub fn show_campaign_summary(
    ctx: &egui::Context,
    campaign: &Campaign,
    theater: &str,
    state: &mut SummaryUiState,
    font_scale: f32,
) -> Option<SummaryAction> {
    if !state.open {
        return None;
    }
    let outcome = campaign.resolved_outcome().unwrap_or(CampaignOutcome::Resigned);
    let screen = ctx.screen_rect();
    let mut action: Option<SummaryAction> = None;

    // Subtle dark backdrop so the live globe glows softly behind the modal.
    egui::Area::new(egui::Id::new("campaign_summary_scrim"))
        .fixed_pos(screen.min)
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(5, 8, 14, 152));
        });

    let max_modal_w = (screen.width() - 32.0).max(320.0);
    let max_modal_h = (screen.height() - 44.0).max(320.0);
    let modal_w = (screen.width() - 64.0).clamp(760.0_f32.min(max_modal_w), 1040.0_f32.min(max_modal_w));
    let modal_h = (screen.height() - 88.0).clamp(500.0_f32.min(max_modal_h), 700.0_f32.min(max_modal_h));

    let scores: Vec<PolityScore> = (0..campaign.polities.len())
        .map(|i| compute_polity_score(campaign, i))
        .collect();
    let mut ranked: Vec<usize> = (0..campaign.polities.len()).collect();
    ranked.sort_by(|&a, &b| {
        campaign.polities[b]
            .alive
            .cmp(&campaign.polities[a].alive)
            .then_with(|| scores[b].total.cmp(&scores[a].total))
            .then_with(|| a.cmp(&b))
    });

    let observer = campaign.is_observer();
    let spotlight_id = if observer {
        ranked.first().copied().unwrap_or(0)
    } else {
        campaign.polities.iter().position(|p| p.is_player).unwrap_or(0)
    };
    let spotlight_rank = ranked.iter().position(|&i| i == spotlight_id).map_or(1, |r| r + 1);
    let spotlight_score = scores.get(spotlight_id).copied().unwrap_or_default();

    let (accent, headline_col) = match outcome {
        CampaignOutcome::Victory => (GOOD, BRASS_BRIGHT),
        CampaignOutcome::Defeat => (BAD, Color32::from_rgb(255, 142, 128)),
        CampaignOutcome::Resigned => (BRASS, TEXT_HEAD),
    };

    egui::Area::new(egui::Id::new("campaign_summary_modal"))
        .anchor(Align2::CENTER_CENTER, [0.0, 4.0])
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::none()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.3, BRASS))
                .rounding(egui::Rounding::same(8.0))
                .shadow(egui::epaint::Shadow {
                    offset: egui::vec2(0.0, 10.0),
                    blur: 28.0,
                    spread: 2.0,
                    color: Color32::from_black_alpha(190),
                })
                .inner_margin(egui::Margin::same(18.0))
                .show(ui, |ui| {
                    ui.set_width(modal_w);
                    ui.set_min_height(modal_h);
                    ui.set_max_height(modal_h);

                    // Top accent bar.
                    let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(modal_w, 3.0), egui::Sense::hover());
                    ui.painter().rect_filled(bar_rect, 1.5, accent);
                    ui.add_space(10.0);

                    // ---- Header Banner ----
                    ui.horizontal(|ui| {
                        // Spotlight heraldry swatch + headline.
                        let pcol = campaign
                            .polities
                            .get(spotlight_id)
                            .map_or(BRASS, |p| c32(lighten(p.color, 0.2), 1.0));
                        let (crest_rect, _) = ui.allocate_exact_size(egui::vec2(6.0, 50.0), egui::Sense::hover());
                        ui.painter().rect_filled(crest_rect, 2.5, pcol);
                        ui.add_space(6.0);

                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(outcome.headline())
                                        .size(23.0 * font_scale)
                                        .strong()
                                        .color(headline_col),
                                );
                                ui.add_space(8.0);
                                let start_era = campaign.start_era.unwrap_or(campaign.era);
                                let era_span = if start_era != campaign.era {
                                    format!("{} > {}", start_era.short_label(), campaign.era.label())
                                } else {
                                    campaign.era.label().to_string()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{theater}  •  {era_span}  •  {}",
                                        format_duration(campaign.sim_days)
                                    ))
                                    .size(12.5 * font_scale)
                                    .color(BRASS),
                                );
                            });
                            if let Some(msg) = &campaign.game_over {
                                ui.label(RichText::new(msg).size(13.0 * font_scale).color(TEXT_BODY));
                            }
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            egui::Frame::none()
                                .fill(CARD_INNER_BG)
                                .stroke(Stroke::new(1.0, BRASS_DIM))
                                .rounding(egui::Rounding::same(6.0))
                                .inner_margin(egui::Margin::symmetric(14.0, 7.0))
                                .show(ui, |ui| {
                                    ui.set_min_width(170.0);
                                    ui.set_max_width(220.0);
                                    ui.vertical_centered(|ui| {
                                        let pname = campaign.polity_name(spotlight_id);
                                        let header = if observer {
                                            let tag = if outcome == CampaignOutcome::Victory { "Winner" } else { "Leader" };
                                            format!("{tag}: {pname}  •  #1 of {}", campaign.polities.len().max(1))
                                        } else {
                                            format!(
                                                "{pname}  •  Rank #{spotlight_rank} of {}",
                                                campaign.polities.len().max(1)
                                            )
                                        };
                                        ui.label(
                                            RichText::new(header)
                                                .small()
                                                .strong()
                                                .color(pcol),
                                        );
                                        ui.label(
                                            RichText::new(format!("{} pts", fmt_int(spotlight_score.total)))
                                                .size(18.0 * font_scale)
                                                .strong()
                                                .monospace()
                                                .color(BRASS_BRIGHT),
                                        );
                                    });
                                });
                        });
                    });

                    ui.add_space(10.0);

                    // ---- AoE2-Style Tab Bar ----
                    ui.horizontal(|ui| {
                        for (tab, lbl) in [
                            (SummaryTab::Overview, "Overview"),
                            (SummaryTab::Timeline, "Timeline"),
                            (SummaryTab::Military, "Military"),
                            (SummaryTab::Economy, "Economy"),
                            (SummaryTab::Technology, "Technology & Empire"),
                            (SummaryTab::Chronicle, "Chronicle"),
                        ] {
                            if tab_pill(ui, lbl, state.tab == tab) {
                                state.tab = tab;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // ---- Main Content Area (leaves fixed space for footer) ----
                    let body_h = (modal_h - 178.0).max(260.0);
                    egui::ScrollArea::vertical()
                        .id_source("campaign_summary_body")
                        .min_scrolled_height(body_h)
                        .max_height(body_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| match state.tab {
                            SummaryTab::Overview => render_overview(ui, campaign, &ranked, &scores),
                            SummaryTab::Timeline => render_timeline(ui, campaign, state, &ranked, modal_w - 8.0, font_scale),
                            SummaryTab::Military => render_military(ui, campaign, &ranked, &scores),
                            SummaryTab::Economy => render_economy(ui, campaign, &ranked, &scores),
                            SummaryTab::Technology => render_technology(ui, campaign, &ranked, &scores),
                            SummaryTab::Chronicle => render_chronicle(ui, campaign, state),
                        });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // ---- Footer Action Bar ----
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Return to Map").strong().color(TEXT_HEAD))
                                    .fill(PILL_BG)
                                    .stroke(Stroke::new(1.0, BRASS_DIM))
                                    .min_size(egui::vec2(124.0, 30.0)),
                            )
                            .on_hover_text("Close the summary to inspect the final globe (re-open anytime from the top bar)")
                            .clicked()
                        {
                            action = Some(SummaryAction::ReturnToMap);
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Save Archive").color(TEXT_BODY))
                                    .fill(PILL_BG)
                                    .stroke(Stroke::new(1.0, EDGE_DIM))
                                    .min_size(egui::vec2(106.0, 30.0)),
                            )
                            .on_hover_text("Save this concluded campaign and full timeline to saves/")
                            .clicked()
                        {
                            action = Some(SummaryAction::SaveArchive);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let new_lbl = if observer { "Watch New Battle" } else { "Start New Campaign" };
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(new_lbl).strong().color(Color32::from_rgb(16, 18, 24)))
                                        .fill(BRASS)
                                        .stroke(Stroke::new(1.0, BRASS_BRIGHT))
                                        .min_size(egui::vec2(158.0, 30.0)),
                                )
                                .clicked()
                            {
                                action = Some(SummaryAction::StartNewCampaign(state.next_theater));
                            }
                            egui::ComboBox::from_id_source("summary_next_theater")
                                .selected_text(state.next_theater)
                                .width(136.0)
                                .show_ui(ui, |ui| {
                                    for &t in &THEATERS {
                                        ui.selectable_value(&mut state.next_theater, t, t);
                                    }
                                });
                            ui.label(RichText::new("Theater:").small().color(TEXT_DIM));
                        });
                    });
                });
        });

    action
}

// ---------------------------------------------------------------------------
// Overview Tab: Ranked Scoreboard + Campaign Honors
// ---------------------------------------------------------------------------

fn polity_name_cell(ui: &mut egui::Ui, c: &Campaign, pid: usize, rank: Option<usize>) {
    let p = &c.polities[pid];
    let col = if p.alive {
        c32(lighten(p.color, 0.25), 1.0)
    } else {
        c32(lighten(p.color, 0.10), 0.55)
    };
    ui.horizontal(|ui| {
        if let Some(r) = rank {
            let rcol = if r == 1 { BRASS_BRIGHT } else { TEXT_DIM };
            ui.label(RichText::new(format!("#{r}")).monospace().strong().color(rcol));
        }
        let (sw, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
        ui.painter().rect_filled(sw, 2.0, c32(p.color, if p.alive { 1.0 } else { 0.45 }));
        let mut label = p.name.clone();
        if p.is_player {
            label.push_str(" (you)");
        }
        if !p.alive {
            label.push_str("  [fallen]");
        }
        ui.label(RichText::new(label).strong().color(col));
    });
}

fn leader_text(val: String, is_leader: bool) -> RichText {
    if is_leader {
        RichText::new(format!("* {val}")).monospace().strong().color(BRASS_BRIGHT)
    } else {
        RichText::new(val).monospace().color(TEXT_BODY)
    }
}

fn distinct_max_u32(vals: impl Iterator<Item = u32>) -> Option<u32> {
    let v: Vec<u32> = vals.collect();
    let max = v.iter().copied().max()?;
    if max == 0 {
        return None;
    }
    let tied = v.iter().filter(|&&x| x == max).count();
    if v.len() > 1 && tied == v.len() {
        None
    } else {
        Some(max)
    }
}

fn distinct_max_f32(vals: impl Iterator<Item = f32>, min_val: f32) -> Option<f32> {
    let v: Vec<f32> = vals.collect();
    let max = v.iter().copied().fold(0.0f32, f32::max);
    if max < min_val {
        return None;
    }
    let tied = v.iter().filter(|&&x| (x - max).abs() < 1e-2).count();
    if v.len() > 1 && tied == v.len() {
        None
    } else {
        Some(max)
    }
}

fn render_overview(ui: &mut egui::Ui, c: &Campaign, ranked: &[usize], scores: &[PolityScore]) {
    let max_mil = distinct_max_u32(scores.iter().map(|s| s.military));
    let max_eco = distinct_max_u32(scores.iter().map(|s| s.economy));
    let max_ter = distinct_max_u32(scores.iter().map(|s| s.territory));
    let max_tec = distinct_max_u32(scores.iter().map(|s| s.technology));
    let max_tot = scores.iter().map(|s| s.total).max().unwrap_or(1).max(1);
    let full_w = ui.available_width();

    ui.label(RichText::new("FINAL STANDINGS & SCORE BREAKDOWN").small().strong().color(BRASS));
    ui.add_space(4.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 26.0).max(400.0));
            egui::Grid::new("summary_overview_grid")
                .num_columns(8)
                .spacing([20.0, 8.0])
                .striped(true)
                .show(ui, |ui| {
                    for h in ["Realm", "Status", "Military", "Economy", "Territory", "Tech", "Total", "Share"] {
                        ui.label(RichText::new(h).small().strong().color(BRASS));
                    }
                    ui.end_row();

                    for (pos, &pid) in ranked.iter().enumerate() {
                        let p = &c.polities[pid];
                        let s = scores[pid];
                        polity_name_cell(ui, c, pid, Some(pos + 1));

                        let (st_txt, st_col) = if p.alive {
                            if pos == 0 && c.polities.iter().filter(|x| x.alive).count() == 1 {
                                ("Victor".to_string(), GOOD)
                            } else {
                                ("Standing".to_string(), GOOD)
                            }
                        } else if let Some(d) = p.stats.eliminated_day {
                            (format!("Fell d{d:.0}"), BAD)
                        } else {
                            ("Fallen".to_string(), BAD)
                        };
                        ui.label(RichText::new(st_txt).small().color(st_col));

                        ui.label(leader_text(fmt_int(s.military), max_mil == Some(s.military)));
                        ui.label(leader_text(fmt_int(s.economy), max_eco == Some(s.economy)));
                        ui.label(leader_text(fmt_int(s.territory), max_ter == Some(s.territory)));
                        ui.label(leader_text(fmt_int(s.technology), max_tec == Some(s.technology)));
                        ui.label(
                            RichText::new(fmt_int(s.total))
                                .monospace()
                                .strong()
                                .color(if pos == 0 { BRASS_BRIGHT } else { TEXT_HEAD }),
                        );

                        // Compact proportional score bar.
                        let bar_w = 210.0;
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(bar_w, 12.0), egui::Sense::hover());
                        let painter = ui.painter();
                        painter.rect_filled(rect, 3.0, Color32::from_rgba_unmultiplied(24, 32, 46, 200));
                        let frac = (s.total as f32 / max_tot as f32).clamp(0.02, 1.0);
                        let fill = Rect::from_min_size(rect.min, egui::vec2(bar_w * frac, rect.height()));
                        painter.rect_filled(fill, 3.0, c32(p.color, if p.alive { 0.90 } else { 0.45 }));
                        ui.end_row();
                    }
                });
        });

    ui.add_space(14.0);

    // ---- Campaign Honors ----
    let awards = compute_awards(c);
    if !awards.is_empty() {
        ui.label(RichText::new("CAMPAIGN HONORS").small().strong().color(BRASS));
        ui.add_space(6.0);
        let gap = 10.0;
        let card_w = ((full_w - gap * 2.0) / 3.0).max(200.0);
        for row in awards.chunks(3) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for aw in row {
                    let p = &c.polities[aw.polity];
                    let pcol = c32(lighten(p.color, 0.25), 1.0);
                    egui::Frame::none()
                        .fill(CARD_INNER_BG)
                        .stroke(Stroke::new(1.0, BRASS_DIM))
                        .rounding(egui::Rounding::same(6.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                        .show(ui, |ui| {
                            ui.set_min_width(card_w - 26.0);
                            ui.set_max_width(card_w - 26.0);
                            ui.set_min_height(46.0);
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(egui::vec2(4.0, 42.0), egui::Sense::hover());
                                ui.painter().rect_filled(r, 2.0, c32(p.color, 1.0));
                                ui.add_space(4.0);
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(aw.title).small().strong().color(BRASS_BRIGHT));
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&p.name).strong().color(pcol));
                                        ui.label(RichText::new("•").small().color(TEXT_DIM));
                                        ui.label(RichText::new(&aw.value_text).small().monospace().color(TEXT_HEAD));
                                    });
                                    ui.label(RichText::new(aw.subtitle).small().color(TEXT_DIM));
                                });
                            });
                        });
                }
            });
            ui.add_space(gap);
        }
    }
}

// ---------------------------------------------------------------------------
// Timeline Tab: Iconic AoE2 Stacked Area + Multi-Metric Line Chart
// ---------------------------------------------------------------------------

fn render_timeline(
    ui: &mut egui::Ui,
    c: &Campaign,
    state: &mut SummaryUiState,
    ranked: &[usize],
    avail_w: f32,
    font_scale: f32,
) {
    // Metric selector pills.
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("METRIC").small().strong().color(BRASS));
        ui.add_space(4.0);
        for m in TimelineMetric::ALL {
            if sub_pill(ui, m.label(), state.metric == m) {
                state.metric = m;
            }
        }
    });
    ui.add_space(8.0);

    // Ensure at least 2 points if the campaign ended on Day 0 or loaded from a legacy save.
    let mut samples = c.history.samples.clone();
    if samples.is_empty() {
        samples.push(natural_frontiers::summary::build_history_sample(c));
    }
    if samples.len() == 1 {
        let mut s2 = samples[0].clone();
        s2.day = (s2.day + 1.0).max(1.0);
        samples.push(s2);
    }

    let plot_h = 290.0;
    let plot_w = (avail_w - 8.0).max(520.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(10.0))
        .show(ui, |ui| {
            let (outer, resp) = ui.allocate_exact_size(egui::vec2(plot_w - 20.0, plot_h), egui::Sense::hover());
            let painter = ui.painter_at(outer);

            let pad_l = (52.0 * font_scale.max(1.0)).min(84.0);
            let pad_r = 16.0;
            let pad_t = (24.0 * font_scale.max(1.0)).min(36.0); // room for milestone pips
            let pad_b = (26.0 * font_scale.max(1.0)).min(38.0); // room for day ticks
            let chart = Rect::from_min_max(
                Pos2::new(outer.left() + pad_l, outer.top() + pad_t),
                Pos2::new(outer.right() - pad_r, outer.bottom() - pad_b),
            );

            // Subtle dark chart background & border.
            painter.rect_filled(chart, 3.0, Color32::from_rgba_unmultiplied(6, 9, 15, 210));

            let min_day = samples.first().map_or(0.0, |s| s.day);
            let max_day = samples.last().map_or(1.0, |s| s.day).max(min_day + 1.0);
            let day_to_x = |d: f32| -> f32 {
                let t = ((d - min_day) / (max_day - min_day)).clamp(0.0, 1.0);
                chart.left() + t * chart.width()
            };

            let n_pol = c.polities.len();
            let metric = state.metric;

            if metric == TimelineMetric::TerritoryShare {
                // Iconic AoE2 stacked 100% territory-share ribbon chart.
                // Order polities by final rank (bottom = rank #1 so the winner builds a solid foundation).
                let stack_order: Vec<usize> = ranked.to_vec();
                let ns = samples.len();
                let mut cum = vec![vec![0.0f32; ns]; n_pol + 1];

                for si in 0..ns {
                    let s = &samples[si];
                    let sum: f32 = (0..n_pol).map(|p| metric.value(s, p).max(0.0)).sum();
                    let denom = if sum > 1e-4 { sum } else { 1.0 };
                    let mut acc = 0.0f32;
                    for (layer, &pid) in stack_order.iter().enumerate() {
                        cum[layer][si] = acc;
                        let frac = if sum > 1e-4 {
                            metric.value(s, pid).max(0.0) / denom
                        } else if layer == 0 {
                            1.0
                        } else {
                            0.0
                        };
                        acc = (acc + frac).min(1.0);
                        cum[layer + 1][si] = acc;
                    }
                }

                // Draw each stacked ribbon as a single triangle-strip Mesh + crisp top contour.
                for (layer, &pid) in stack_order.iter().enumerate() {
                    let pcol = c.polities[pid].color;
                    let focused = state.focused_polity;
                    let alpha = match focused {
                        Some(f) if f == pid => 0.94,
                        Some(_) => 0.28,
                        None => 0.80,
                    };
                    let fill = c32(pcol, alpha);
                    let mut mesh = egui::Mesh::default();
                    let mut top_pts = Vec::with_capacity(ns);
                    for si in 0..ns {
                        let x = day_to_x(samples[si].day);
                        let y_bot = chart.bottom() - cum[layer][si] * chart.height();
                        let y_top = chart.bottom() - cum[layer + 1][si] * chart.height();
                        top_pts.push(Pos2::new(x, y_top));
                        let idx = mesh.vertices.len() as u32;
                        mesh.colored_vertex(Pos2::new(x, y_bot), fill);
                        mesh.colored_vertex(Pos2::new(x, y_top), fill);
                        if si > 0 {
                            mesh.add_triangle(idx - 2, idx, idx - 1);
                            mesh.add_triangle(idx, idx + 1, idx - 1);
                        }
                    }
                    painter.add(egui::Shape::mesh(mesh));
                    let stroke_col = c32(lighten(pcol, 0.35), if focused == Some(pid) { 0.95 } else { 0.42 });
                    painter.add(egui::Shape::line(top_pts, Stroke::new(1.0, stroke_col)));
                }

                // Horizontal % gridlines drawn lightly over the ribbons.
                for pct in [0, 25, 50, 75, 100] {
                    let y = chart.bottom() - (pct as f32 / 100.0) * chart.height();
                    painter.line_segment(
                        [Pos2::new(chart.left(), y), Pos2::new(chart.right(), y)],
                        Stroke::new(0.8, Color32::from_rgba_unmultiplied(230, 236, 245, 34)),
                    );
                    painter.text(
                        Pos2::new(chart.left() - 6.0, y),
                        Align2::RIGHT_CENTER,
                        format!("{pct}%"),
                        FontId::monospace(10.0 * font_scale),
                        TEXT_DIM,
                    );
                }
            } else {
                // Multi-series line chart with horizontal gridlines.
                let mut y_max = 1.0f32;
                for s in &samples {
                    for pid in 0..n_pol {
                        y_max = y_max.max(metric.value(s, pid));
                    }
                }
                let nice_max = nice_ceil(y_max);
                let val_to_y = |v: f32| -> f32 {
                    let t = (v / nice_max).clamp(0.0, 1.0);
                    chart.bottom() - t * chart.height()
                };

                for step in 0..=4 {
                    let frac = step as f32 / 4.0;
                    let y = chart.bottom() - frac * chart.height();
                    painter.line_segment(
                        [Pos2::new(chart.left(), y), Pos2::new(chart.right(), y)],
                        Stroke::new(0.8, Color32::from_rgba_unmultiplied(120, 140, 170, 48)),
                    );
                    painter.text(
                        Pos2::new(chart.left() - 6.0, y),
                        Align2::RIGHT_CENTER,
                        metric.fmt_axis(nice_max * frac),
                        FontId::monospace(10.0 * font_scale),
                        TEXT_DIM,
                    );
                }

                // Draw polities (draw focused / player last so it sits cleanly on top).
                let mut draw_order: Vec<usize> = ranked.iter().rev().copied().collect();
                if let Some(f) = state.focused_polity {
                    if let Some(pos) = draw_order.iter().position(|&x| x == f) {
                        let p = draw_order.remove(pos);
                        draw_order.push(p);
                    }
                }

                let default_highlight = if c.is_observer() {
                    ranked.first().copied()
                } else {
                    c.polities.iter().position(|p| p.is_player)
                };
                for &pid in &draw_order {
                    let pcol = c.polities[pid].color;
                    let is_focus = state.focused_polity == Some(pid);
                    let is_spotlight = default_highlight == Some(pid);
                    let dimmed = state.focused_polity.is_some() && !is_focus;
                    let line_alpha = if dimmed { 0.25 } else { 0.96 };
                    let width = if is_focus { 2.8 } else if is_spotlight { 2.4 } else { 1.8 };
                    let line_col = c32(lighten(pcol, if is_focus { 0.25 } else { 0.12 }), line_alpha);

                    let pts: Vec<Pos2> = samples
                        .iter()
                        .map(|s| Pos2::new(day_to_x(s.day), val_to_y(metric.value(s, pid))))
                        .collect();

                    // Soft under-fill for the focused or spotlight series.
                    if is_focus || (state.focused_polity.is_none() && is_spotlight) {
                        let fill_col = c32(pcol, 0.14);
                        let mut mesh = egui::Mesh::default();
                        for (i, &pt) in pts.iter().enumerate() {
                            let idx = mesh.vertices.len() as u32;
                            mesh.colored_vertex(Pos2::new(pt.x, chart.bottom()), fill_col);
                            mesh.colored_vertex(pt, fill_col);
                            if i > 0 {
                                mesh.add_triangle(idx - 2, idx, idx - 1);
                                mesh.add_triangle(idx, idx + 1, idx - 1);
                            }
                        }
                        painter.add(egui::Shape::mesh(mesh));
                    }

                    painter.add(egui::Shape::line(pts.clone(), Stroke::new(width, line_col)));
                    if let Some(&last_pt) = pts.last() {
                        painter.circle_filled(last_pt, if is_focus { 3.8 } else { 2.8 }, line_col);
                    }
                }
            }

            // Chart frame border.
            painter.rect_stroke(chart, 3.0, Stroke::new(1.0, EDGE_DIM));

            // X-axis day ticks.
            let x_ticks = 5usize;
            for t in 0..=x_ticks {
                let frac = t as f32 / x_ticks as f32;
                let day = min_day + frac * (max_day - min_day);
                let x = chart.left() + frac * chart.width();
                painter.line_segment(
                    [Pos2::new(x, chart.bottom()), Pos2::new(x, chart.bottom() + 4.0)],
                    Stroke::new(1.0, EDGE_DIM),
                );
                let align = if t == 0 {
                    Align2::LEFT_TOP
                } else if t == x_ticks {
                    Align2::RIGHT_TOP
                } else {
                    Align2::CENTER_TOP
                };
                painter.text(
                    Pos2::new(x, chart.bottom() + 6.0),
                    align,
                    format!("Day {day:.0}"),
                    FontId::monospace(10.0 * font_scale),
                    TEXT_DIM,
                );
            }

            // ---- Milestone Rail along top of chart ----
            let rail_y = outer.top() + pad_t * 0.46;
            painter.text(
                Pos2::new(chart.left() - 6.0, rail_y),
                Align2::RIGHT_CENTER,
                "Events",
                FontId::proportional(9.5 * font_scale),
                TEXT_DIM,
            );
            for m in &c.history.milestones {
                if matches!(m.kind, MilestoneKind::WarDeclared | MilestoneKind::AllianceFormed)
                    && c.history.milestones.len() > 28
                {
                    // Keep the rail legible when many routine diplomatic events occurred.
                    continue;
                }
                let x = day_to_x(m.day);
                let pcol = c
                    .polities
                    .get(m.polity)
                    .map_or(BRASS, |p| c32(lighten(p.color, 0.25), 1.0));
                paint_milestone_pip(&painter, Pos2::new(x, rail_y), m.kind, pcol);
            }

            // ---- Interactive Hover Crosshair & Glass Tooltip ----
            if let Some(pos) = resp.hover_pos() {
                if chart.expand2(egui::vec2(6.0, 22.0)).contains(pos) {
                    let frac = ((pos.x - chart.left()) / chart.width()).clamp(0.0, 1.0);
                    let hover_day = min_day + frac * (max_day - min_day);
                    let nearest_idx = samples
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| (a.day - hover_day).abs().total_cmp(&(b.day - hover_day).abs()))
                        .map_or(0, |(i, _)| i);
                    let sample = &samples[nearest_idx];
                    let sx = day_to_x(sample.day);

                    painter.line_segment(
                        [Pos2::new(sx, chart.top()), Pos2::new(sx, chart.bottom())],
                        Stroke::new(1.1, BRASS_BRIGHT),
                    );

                    // Compute readout rows sorted descending at `sample`.
                    let total_raw: f32 = if metric == TimelineMetric::TerritoryShare {
                        (0..n_pol).map(|p| metric.value(sample, p).max(0.0)).sum::<f32>().max(1e-4)
                    } else {
                        1.0
                    };
                    let mut rows: Vec<(usize, f32)> = (0..n_pol)
                        .map(|pid| {
                            let raw = metric.value(sample, pid);
                            let v = if metric == TimelineMetric::TerritoryShare {
                                100.0 * raw.max(0.0) / total_raw
                            } else {
                                raw
                            };
                            (pid, v)
                        })
                        .collect();
                    rows.sort_by(|a, b| b.1.total_cmp(&a.1));

                    let window = ((max_day - min_day) * 0.035).max(3.5);
                    let nearby: Vec<&TimelineMilestone> = c
                        .history
                        .milestones
                        .iter()
                        .filter(|m| (m.day - sample.day).abs() <= window)
                        .take(3)
                        .collect();

                    egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), egui::Id::new("timeline_hover_tip"), |ui| {
                        ui.set_min_width(185.0);
                        ui.label(
                            RichText::new(format!("Day {:.0}  •  {}", sample.day, metric.label()))
                                .small()
                                .strong()
                                .color(BRASS_BRIGHT),
                        );
                        ui.separator();
                        for (pid, val) in rows {
                            let p = &c.polities[pid];
                            let alive_then = sample.polities.get(pid).is_some_and(|ps| ps.alive);
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                                ui.painter().rect_filled(r, 2.0, c32(p.color, if alive_then { 1.0 } else { 0.35 }));
                                ui.label(
                                    RichText::new(&p.name)
                                        .small()
                                        .color(if alive_then { TEXT_HEAD } else { TEXT_DIM }),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(metric.fmt_val(val))
                                            .small()
                                            .monospace()
                                            .color(if alive_then { TEXT_BODY } else { TEXT_DIM }),
                                    );
                                });
                            });
                        }
                        if !nearby.is_empty() {
                            ui.separator();
                            for m in nearby {
                                ui.label(RichText::new(format!("d{:.0}: {}", m.day, m.label)).small().color(WARN));
                            }
                        }
                    });
                }
            }
        });

    ui.add_space(8.0);

    // ---- Interactive Realm Legend (click to focus/isolate a realm) ----
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("REALMS (click to isolate):").small().color(TEXT_DIM));
        for &pid in ranked {
            let p = &c.polities[pid];
            let active = state.focused_polity == Some(pid);
            let col = c32(lighten(p.color, 0.22), 1.0);
            let mut lbl = p.name.clone();
            if p.is_player {
                lbl.push_str(" (you)");
            }
            if let Some(d) = p.stats.eliminated_day {
                lbl.push_str(&format!("  [d{d:.0}]"));
            }
            let resp = ui.add(
                egui::Button::new(RichText::new(lbl).small().strong().color(if active { Color32::WHITE } else { col }))
                    .fill(if active {
                        c32(p.color, 0.42)
                    } else {
                        Color32::from_rgba_unmultiplied(18, 24, 35, 200)
                    })
                    .stroke(Stroke::new(1.0, if active { col } else { c32(p.color, 0.45) }))
                    .rounding(egui::Rounding::same(4.0)),
            );
            if resp.clicked() {
                state.focused_polity = if active { None } else { Some(pid) };
            }
        }
        if state.focused_polity.is_some() && ui.small_button("Show All").clicked() {
            state.focused_polity = None;
        }
    });

    ui.add_space(4.0);
    // Compact milestone icon legend.
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Timeline pins:").small().color(TEXT_DIM));
        for (kind, desc) in [
            (MilestoneKind::EpochAdvance, "Epoch advance"),
            (MilestoneKind::CapitalFall, "Capital seized"),
            (MilestoneKind::Elimination, "Realm fallen"),
            (MilestoneKind::CoalitionFormed, "Coalition"),
            (MilestoneKind::WarDeclared, "War"),
            (MilestoneKind::AllianceFormed, "Alliance"),
            (MilestoneKind::Revolt, "Revolt"),
            (MilestoneKind::Supremacy, "Supremacy"),
        ] {
            let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
            paint_milestone_pip(ui.painter(), r.center(), kind, BRASS_BRIGHT);
            ui.label(RichText::new(desc).small().color(TEXT_DIM));
            ui.add_space(6.0);
        }
    });
}

fn paint_milestone_pip(painter: &egui::Painter, center: Pos2, kind: MilestoneKind, pcol: Color32) {
    match kind {
        MilestoneKind::Supremacy => {
            // Gold ring around a solid core
            painter.circle_filled(center, 2.2, BRASS_BRIGHT);
            painter.circle_stroke(center, 4.8, Stroke::new(1.5, pcol));
        }
        MilestoneKind::Revolt => {
            // Red upright bar with a crossbar: a raised banner
            let s = Stroke::new(1.8, BAD);
            painter.line_segment([center + Vec2::new(-2.0, 4.6), center + Vec2::new(-2.0, -4.6)], s);
            painter.rect_filled(
                egui::Rect::from_min_size(center + Vec2::new(-2.0, -4.6), Vec2::new(6.5, 4.6)),
                0.0,
                pcol,
            );
        }
        MilestoneKind::EpochAdvance => {
            // Gold diamond
            let r = 4.5;
            let pts = vec![
                center + Vec2::new(0.0, -r),
                center + Vec2::new(r, 0.0),
                center + Vec2::new(0.0, r),
                center + Vec2::new(-r, 0.0),
            ];
            painter.add(egui::Shape::convex_polygon(pts, BRASS_BRIGHT, Stroke::new(1.0, pcol)));
        }
        MilestoneKind::CapitalFall => {
            // Amber upward triangle
            let r = 4.6;
            let pts = vec![
                center + Vec2::new(0.0, -r),
                center + Vec2::new(r, r * 0.85),
                center + Vec2::new(-r, r * 0.85),
            ];
            painter.add(egui::Shape::convex_polygon(pts, WARN, Stroke::new(0.9, pcol)));
        }
        MilestoneKind::Elimination => {
            // Red X over dark pip
            painter.circle_filled(center, 4.6, Color32::from_rgba_unmultiplied(30, 12, 14, 235));
            let s = 3.2;
            painter.line_segment([center + Vec2::new(-s, -s), center + Vec2::new(s, s)], Stroke::new(1.6, BAD));
            painter.line_segment([center + Vec2::new(s, -s), center + Vec2::new(-s, s)], Stroke::new(1.6, BAD));
        }
        MilestoneKind::CoalitionFormed => {
            painter.circle(center, 4.0, pcol, Stroke::new(1.2, GOOD));
        }
        MilestoneKind::WarDeclared => {
            painter.circle_filled(center, 2.7, BAD);
        }
        MilestoneKind::AllianceFormed => {
            painter.circle_filled(center, 2.7, GOOD);
        }
    }
}

fn nice_ceil(v: f32) -> f32 {
    if v <= 0.0 || !v.is_finite() {
        return 1.0;
    }
    let exp = v.log10().floor();
    let base = 10.0_f32.powf(exp);
    let frac = v / base;
    let step = if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * base
}

// ---------------------------------------------------------------------------
// Military Tab
// ---------------------------------------------------------------------------

fn render_military(ui: &mut egui::Ui, c: &Campaign, ranked: &[usize], scores: &[PolityScore]) {
    let max_score = distinct_max_u32(scores.iter().map(|s| s.military));
    let max_kills = distinct_max_f32(c.polities.iter().map(|p| p.stats.kills_k), 0.1);
    let max_cap = distinct_max_u32(c.polities.iter().map(|p| p.stats.cities_captured + p.stats.ports_captured));
    let max_peak_army = distinct_max_f32(c.polities.iter().map(|p| p.stats.peak_soldiers_k), 1.0);
    let full_w = ui.available_width();

    ui.label(RichText::new("MILITARY RECORD").small().strong().color(BRASS));
    ui.add_space(4.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 26.0).max(400.0));
            egui::Grid::new("summary_military_grid")
                .num_columns(10)
                .spacing([18.0, 9.0])
                .striped(true)
                .show(ui, |ui| {
                    for (h, tip) in [
                        ("Realm", "Polity"),
                        ("Score", "Military score pillar"),
                        ("Inflicted", "Enemy soldiers & sailors killed (thousands)"),
                        ("Losses", "Own war dead from battle, attrition, and sunken ships"),
                        ("K/D", "Inflicted / own casualties ratio"),
                        ("Armies", "Armies raised (destroyed)"),
                        ("Fleets", "Fleets launched (sunk)"),
                        ("Scouts", "Scout detachments raised"),
                        ("Seized", "Enemy cities + ports captured (own lost)"),
                        ("Peak Army", "Largest simultaneous standing army (thousands)"),
                    ] {
                        ui.label(RichText::new(h).small().strong().color(BRASS)).on_hover_text(tip);
                    }
                    ui.end_row();

                    for &pid in ranked {
                        let p = &c.polities[pid];
                        let s = &p.stats;
                        let sc = scores[pid].military;
                        polity_name_cell(ui, c, pid, None);
                        ui.label(leader_text(fmt_int(sc), max_score == Some(sc)));
                        ui.label(leader_text(
                            format!("{:.1}k", s.kills_k),
                            max_kills.is_some_and(|m| (s.kills_k - m).abs() < 1e-2),
                        ));
                        ui.label(RichText::new(format!("{:.1}k", p.casualties_k)).monospace().color(BAD));
                        ui.label(RichText::new(format_kd(s.kills_k, p.casualties_k)).monospace().color(TEXT_HEAD));
                        ui.label(
                            RichText::new(format!("{} ({})", p.armies_raised(), s.armies_lost))
                                .monospace()
                                .color(TEXT_BODY),
                        );
                        ui.label(
                            RichText::new(format!("{} ({})", p.fleets_launched(), s.fleets_lost))
                                .monospace()
                                .color(TEXT_BODY),
                        );
                        ui.label(RichText::new(format!("{}", p.scouts_raised())).monospace().color(TEXT_DIM));
                        let cap = s.cities_captured + s.ports_captured;
                        let lost = s.cities_lost + s.ports_lost;
                        ui.label(leader_text(format!("{cap} (-{lost})"), max_cap == Some(cap)));
                        ui.label(leader_text(
                            format!("{:.1}k", s.peak_soldiers_k),
                            max_peak_army.is_some_and(|m| (s.peak_soldiers_k - m).abs() < 1e-2),
                        ));
                        ui.end_row();
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Economy Tab
// ---------------------------------------------------------------------------

fn render_economy(ui: &mut egui::Ui, c: &Campaign, ranked: &[usize], scores: &[PolityScore]) {
    let max_score = distinct_max_u32(scores.iter().map(|s| s.economy));
    let max_total = distinct_max_f32(c.polities.iter().map(|p| p.stats.total_gold_earned()), 1.0);
    let max_sea = distinct_max_f32(c.polities.iter().map(|p| p.stats.total_sea_trade_gold), 1.0);
    let max_land = distinct_max_f32(c.polities.iter().map(|p| p.stats.total_land_trade_gold), 1.0);
    let full_w = ui.available_width();

    ui.label(RichText::new("TREASURY, HARVEST & COMMERCE").small().strong().color(BRASS));
    ui.add_space(4.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 26.0).max(400.0));
            egui::Grid::new("summary_economy_grid")
                .num_columns(10)
                .spacing([18.0, 9.0])
                .striped(true)
                .show(ui, |ui| {
                    for (h, tip) in [
                        ("Realm", "Polity"),
                        ("Score", "Economy score pillar"),
                        ("Total Gold", "Cumulative gross gold earned across the campaign"),
                        ("Harvest", "Cumulative gold from arable land control"),
                        ("Sea Trade", "Cumulative gold from maritime shipping trunks"),
                        ("Road Trade", "Cumulative gold from overland highway & rail trunks"),
                        ("Markets", "Cumulative urban tax from Grand Markets"),
                        ("Peak Net/d", "Highest daily net surplus achieved"),
                        ("Treasury", "Final treasury balance"),
                        ("Subsidies", "Gold sent / received in diplomatic subsidies"),
                    ] {
                        ui.label(RichText::new(h).small().strong().color(BRASS)).on_hover_text(tip);
                    }
                    ui.end_row();

                    for &pid in ranked {
                        let p = &c.polities[pid];
                        let s = &p.stats;
                        let sc = scores[pid].economy;
                        let tot = s.total_gold_earned();
                        polity_name_cell(ui, c, pid, None);
                        ui.label(leader_text(fmt_int(sc), max_score == Some(sc)));
                        ui.label(leader_text(
                            format!("{}g", fmt_int(tot.round() as u32)),
                            max_total.is_some_and(|m| (tot - m).abs() < 1e-2),
                        ));
                        ui.label(
                            RichText::new(format!("{}g", fmt_int(s.total_harvest_gold.round() as u32)))
                                .monospace()
                                .color(TEXT_BODY),
                        );
                        ui.label(leader_text(
                            format!("{}g", fmt_int(s.total_sea_trade_gold.round() as u32)),
                            max_sea.is_some_and(|m| (s.total_sea_trade_gold - m).abs() < 1e-2),
                        ));
                        ui.label(leader_text(
                            format!("{}g", fmt_int(s.total_land_trade_gold.round() as u32)),
                            max_land.is_some_and(|m| (s.total_land_trade_gold - m).abs() < 1e-2),
                        ));
                        ui.label(
                            RichText::new(format!("{}g", fmt_int(s.total_market_gold.round() as u32)))
                                .monospace()
                                .color(TEXT_DIM),
                        );
                        ui.label(
                            RichText::new(format!("{:+.1}/d", s.peak_net_income))
                                .monospace()
                                .color(if s.peak_net_income >= 0.0 { GOOD } else { BAD }),
                        );
                        ui.label(
                            RichText::new(format!("{:.0}g", p.treasury))
                                .monospace()
                                .color(Color32::from_rgb(245, 214, 120)),
                        );
                        let sub = if s.subsidies_sent > 0.5 || s.subsidies_received > 0.5 {
                            format!("-{:.0}/+{:.0}", s.subsidies_sent, s.subsidies_received)
                        } else {
                            "-".to_string()
                        };
                        ui.label(RichText::new(sub).small().monospace().color(TEXT_DIM));
                        ui.end_row();
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Technology & Empire Tab (with AoE2-style Epoch Advance Timestamps)
// ---------------------------------------------------------------------------

fn render_technology(ui: &mut egui::Ui, c: &Campaign, ranked: &[usize], scores: &[PolityScore]) {
    let max_score = distinct_max_u32(scores.iter().map(|s| s.technology));
    let max_techs = distinct_max_u32(c.polities.iter().map(|p| p.tech.unlocked.len() as u32));
    let max_peak_land = distinct_max_f32(c.polities.iter().map(|p| p.stats.peak_land_mass.max(p.land_mass)), 1.0);
    let full_w = ui.available_width();

    // Earliest non-zero day any polity advanced into each epoch (AoE2 fastest-age highlight!).
    let mut earliest_epoch = [None::<f32>; 4];
    for era_i in 0..4 {
        earliest_epoch[era_i] = c
            .polities
            .iter()
            .filter_map(|p| p.stats.epoch_days[era_i])
            .filter(|&d| d > 0.0)
            .min_by(|a, b| a.total_cmp(b));
    }

    ui.label(RichText::new("EPOCHS, TECHNOLOGY & INFRASTRUCTURE").small().strong().color(BRASS));
    ui.add_space(4.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 26.0).max(400.0));
            egui::Grid::new("summary_tech_grid")
                .num_columns(11)
                .spacing([16.0, 9.0])
                .striped(true)
                .show(ui, |ui| {
                    for (h, tip) in [
                        ("Realm", "Polity"),
                        ("Score", "Technology score pillar"),
                        ("Techs", "Technologies unlocked out of 15"),
                        ("Napoleonic", "Day realm entered the Napoleonic Epoch"),
                        ("Rail", "Day realm entered the Railway Age"),
                        ("Modern", "Day realm entered the Modern Epoch"),
                        ("Founded", "New cities + ports founded"),
                        ("Upgrades", "City & port upgrades constructed"),
                        ("Roads", "Highways & railways constructed"),
                        ("Peak Land", "Highest controlled land area (k km^2)"),
                        ("Diplomacy", "Wars declared / Alliances / Peace treaties"),
                    ] {
                        ui.label(RichText::new(h).small().strong().color(BRASS)).on_hover_text(tip);
                    }
                    ui.end_row();

                    for &pid in ranked {
                        let p = &c.polities[pid];
                        let s = &p.stats;
                        let sc = scores[pid].technology;
                        polity_name_cell(ui, c, pid, None);
                        ui.label(leader_text(fmt_int(sc), max_score == Some(sc)));
                        ui.label(leader_text(
                            format!("{}/{}", p.tech.unlocked.len(), TechId::ALL.len()),
                            max_techs == Some(p.tech.unlocked.len() as u32),
                        ));

                        for era in [Era::Napoleonic, Era::Rail, Era::Modern] {
                            let idx = era.index();
                            match s.epoch_days[idx] {
                                Some(d) if d <= 0.0 => {
                                    ui.label(RichText::new("Start").small().monospace().color(TEXT_DIM));
                                }
                                Some(d) => {
                                    let fastest = earliest_epoch[idx].is_some_and(|e| (d - e).abs() < 1e-2);
                                    ui.label(leader_text(format!("d{d:.0}"), fastest));
                                }
                                None => {
                                    ui.label(RichText::new("-").monospace().color(TEXT_DIM));
                                }
                            }
                        }

                        ui.label(
                            RichText::new(format!("{}c {}p", s.cities_founded, s.ports_built))
                                .monospace()
                                .color(TEXT_BODY),
                        );
                        ui.label(RichText::new(format!("{}", s.upgrades_built)).monospace().color(TEXT_BODY));
                        ui.label(RichText::new(format!("{}", s.roads_built)).monospace().color(TEXT_BODY));
                        let peak_l = s.peak_land_mass.max(p.land_mass);
                        ui.label(leader_text(
                            format!("{}k", fmt_int(peak_l.round() as u32)),
                            max_peak_land.is_some_and(|m| (peak_l - m).abs() < 1e-2),
                        ));
                        ui.label(
                            RichText::new(format!("{}W {}A {}P", s.wars_declared, s.alliances_formed, s.peace_treaties))
                                .small()
                                .monospace()
                                .color(TEXT_DIM),
                        );
                        ui.end_row();
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Chronicle Tab: Filterable Milestones & Event Log
// ---------------------------------------------------------------------------

fn render_chronicle(ui: &mut egui::Ui, c: &Campaign, state: &mut SummaryUiState) {
    let full_w = ui.available_width();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("FILTER").small().strong().color(BRASS));
        ui.add_space(4.0);
        for f in [
            ChronicleFilter::AllMilestones,
            ChronicleFilter::Conquests,
            ChronicleFilter::Epochs,
            ChronicleFilter::Diplomacy,
            ChronicleFilter::EventLog,
        ] {
            if sub_pill(ui, f.label(), state.chronicle_filter == f) {
                state.chronicle_filter = f;
            }
        }
    });
    ui.add_space(8.0);

    egui::Frame::none()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0, EDGE_DIM))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 26.0).max(400.0));
            if state.chronicle_filter == ChronicleFilter::EventLog {
                if c.log.is_empty() {
                    ui.label(RichText::new("No campaign log entries recorded.").color(TEXT_DIM));
                }
                for e in c.log.iter().rev() {
                    let col = e
                        .polity
                        .and_then(|p| c.polities.get(p))
                        .map_or(TEXT_DIM, |p| c32(lighten(p.color, 0.42), 0.95));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Day {:>4.0}", e.day)).small().monospace().color(BRASS));
                        ui.label(RichText::new(&e.text).small().color(col));
                    });
                }
            } else {
                let items: Vec<&TimelineMilestone> = c
                    .history
                    .milestones
                    .iter()
                    .filter(|m| state.chronicle_filter.matches(m.kind))
                    .collect();
                if items.is_empty() {
                    ui.label(RichText::new("No milestones recorded for this filter.").color(TEXT_DIM));
                }
                for m in items {
                    let pcol = c
                        .polities
                        .get(m.polity)
                        .map_or(TEXT_BODY, |p| c32(lighten(p.color, 0.35), 1.0));
                    let tag_col = match m.kind {
                        MilestoneKind::EpochAdvance => BRASS_BRIGHT,
                        MilestoneKind::CapitalFall | MilestoneKind::Revolt => WARN,
                        MilestoneKind::Supremacy => BRASS_BRIGHT,
                        MilestoneKind::Elimination => BAD,
                        MilestoneKind::WarDeclared => BAD,
                        MilestoneKind::AllianceFormed | MilestoneKind::CoalitionFormed => GOOD,
                    };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Day {:>4.0}", m.day)).small().monospace().color(TEXT_DIM));
                        ui.label(
                            RichText::new(format!("[{:^11}]", m.kind.label()))
                                .small()
                                .monospace()
                                .strong()
                                .color(tag_col),
                        );
                        ui.label(RichText::new(&m.label).color(pcol));
                    });
                }
            }
        });
}
