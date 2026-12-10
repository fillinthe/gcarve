//! The account box shared by GCarve and GSketch: sign in, create an account, the plan, and the desktop licence gate.
//! Names in it come from `store::app()`; the server and the account are the same for both apps.

use crate::i18n;
use crate::cloud::Cloud;
use crate::{theme, widgets};
use eframe::egui::{self, RichText};

#[derive(Default)]
pub struct Account {
    pub open: bool,
    /// the first session check at start: no flash of the sign-in box while the server answers
    pub startup: bool,
    /// the website sign-in page is open in another tab: poll the session until it is signed in
    pub waiting: bool,
    polled: f64,
    /// email, password, (unused), two-step code
    pub fields: [String; 4],
    /// blocking: the desktop licence (or the site's sign-in rule) holds the app until signed in / licensed
    pub gate: bool,
    /// why the box opened (shown above the fields)
    pub reason: String,
}

impl Account {
    /// The account box: sign in / create an account, or the signed-in summary (plan, links, sign out). Blocking while
    /// `gate` is set (desktop licence, or the site's sign-in rule), else a closable dialog.
    pub fn show(&mut self, ctx: &egui::Context, cloud: &mut Cloud) {
        if !self.open {
            return;
        }
        if self.startup {
            if !cloud.checked {
                return; // still asking the server: no flash of the sign-in box
            }
            self.startup = false;
            if cloud.signed_in() {
                self.open = false; // signed in on the site already: straight into the app
                return;
            }
        }
        if self.gate && (if Cloud::web() { cloud.signed_in() } else { cloud.licensed() }) {
            self.gate = false; // licensed now: straight into the app
            self.open = false;
            return;
        }
        let gate = self.gate; // desktop licence only: the web app is open
        let mut open = true;
        let app = crate::store::app();
        let title = if cloud.signed_in() { crate::i18n::tf("{app} account", &[("app", &app)]) } else if self.reason.starts_with("You were signed out") { crate::i18n::t("Sign in again").into() } else { crate::i18n::tf("Sign in to {app}", &[("app", &app)]) };
        let reason = self.reason.clone();
        let body = |ui: &mut egui::Ui| {
            if !reason.is_empty() && !cloud.signed_in() {
                ui.label(RichText::new(&reason).color(theme::accent()));
                ui.add_space(4.0);
            }
            if let Some(u) = cloud.user.clone() {
                self.fields[1].clear(); // signed in: forget the typed password
                ui.label(RichText::new(crate::i18n::tf("Signed in as {email}", &[("email", &u.email)])).family(widgets::bold_family()));
                let plan = if cloud.ent.plan == "pro" { format!("{app} Pro") } else { i18n::tf("Free plan · {max_projects} cloud projects", &[("max_projects", &cloud.ent.max_projects)]) };
                let desk = if !Cloud::web() && !cloud.ent.desktop { format!(" · the desktop app is part of {app} Pro") } else { String::new() };
                let role = match u.role.as_str() { "superadmin" => crate::i18n::t(" · super admin"), "admin" => crate::i18n::t(" · admin"), _ => "" };
                ui.label(RichText::new(format!("{plan}{role}{desk}")).color(theme::text_dim()));
                if self.gate {
                    let grace = cloud.grace_days_left();
                    let note = if grace > 0 { format!(" (Licence still valid offline for {grace} day(s).)") } else { String::new() };
                    ui.label(RichText::new(i18n::tf("The desktop app is part of {app} Pro. Upgrade on your account page, then press Check again.{note}", &[("app", &app), ("note", &note)])).color(theme::orange()));
                    if ui.add_enabled(cloud.busy == 0, egui::Button::new(crate::i18n::t("Check again"))).clicked() {
                        cloud.check_session(ui.ctx());
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if cloud.ent.plan != "pro" && ui.button(crate::i18n::t("Upgrade to Pro")).clicked() {
                        cloud.open_web(ui.ctx(), "/account/");
                    }
                    if ui.button(crate::i18n::t("Dashboard")).clicked() {
                        cloud.open_web(ui.ctx(), "/dashboard/");
                    }
                    if (u.role == "admin" || u.role == "superadmin") && ui.button(crate::i18n::t("User management")).clicked() {
                        cloud.open_web(ui.ctx(), "/admin/");
                    }
                    if ui.button(crate::i18n::t("♥ Donate")).clicked() {
                        cloud.open_web(ui.ctx(), "/donate/");
                    }
                    if ui.button(crate::i18n::t("Sign out")).clicked() {
                        cloud.sign_out(ui.ctx());
                    }
                });
            } else {
                // one way in for everyone: the website handles sign-in AND sign-up (email link, passkey, password); the
                // password fields below are only a shortcut for people who already have a password
                if let Some(d) = cloud.device.as_ref().filter(|_| !Cloud::web()) {
                    let (code, url) = (d.code.clone(), d.url.clone());
                    ui.label(crate::i18n::t("Finish in your browser. Allow the sign-in there if it shows this code:"));
                    ui.label(RichText::new(code).size(theme::FONT_SIZE * 1.8).family(widgets::bold_family()));
                    ui.horizontal(|ui| {
                        if ui.button(crate::i18n::t("Open the page again")).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                        }
                        if ui.button(crate::i18n::t("Cancel")).clicked() {
                            cloud.cancel_browser_sign_in();
                        }
                    });
                    if !cloud.error.is_empty() && cloud.error != "sign in required" {
                        ui.add(egui::Label::new(RichText::new(&cloud.error).color(theme::danger())).wrap());
                    }
                    return;
                }
                if Cloud::web() && self.waiting {
                    ui.label(crate::i18n::t("Finish in the tab that just opened. This box closes by itself when you are signed in."));
                    // the site's cookie is shared with this tab: ask the server every 3 s
                    let now = ui.input(|i| i.time);
                    if cloud.busy == 0 && now - self.polled > 3.0 {
                        self.polled = now;
                        cloud.check_session(ui.ctx());
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
                    ui.add_space(4.0);
                }
                let go = if Cloud::web() { if self.waiting { crate::i18n::t("Open the sign-in page again") } else { crate::i18n::t("Sign in or create a free account") } } else { crate::i18n::t("Sign in with your browser") };
                if ui.add_enabled(cloud.busy == 0, widgets::Button::new(go).primary(true)).on_hover_text(crate::i18n::t("Sign in or sign up on the website with your email link, passkey or password")).clicked() {
                    if Cloud::web() {
                        self.waiting = true;
                        cloud.open_web(ui.ctx(), "/signin/?signup&next=/app/");
                    } else {
                        cloud.browser_sign_in(ui.ctx());
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new(crate::i18n::t("Already have a password? Sign in here:")).color(theme::text_dim()).small());
                let w = ui.available_width();
                ui.label(crate::i18n::t("Email"));
                ui.add(widgets::field(&mut self.fields[0]).desired_width(w));
                ui.label(crate::i18n::t("Password"));
                ui.add(widgets::field(&mut self.fields[1]).password(true).desired_width(w));
                if cloud.need_code {
                    ui.label(crate::i18n::t("Code from your authenticator app (or a backup code)"));
                    ui.add(widgets::field(&mut self.fields[3]).desired_width(w));
                }
                // "sign in required" is only the answer to the session check of a signed-out visitor, not a mistake of theirs
                if !cloud.error.is_empty() && cloud.error != "sign in required" {
                    ui.add(egui::Label::new(RichText::new(&cloud.error).color(theme::danger())).wrap());
                }
                ui.horizontal(|ui| {
                    let ready = cloud.busy == 0 && self.fields[0].len() > 3 && !self.fields[1].is_empty();
                    if ui.add_enabled(ready, widgets::Button::new(if cloud.busy > 0 { "…" } else { crate::i18n::t("Sign in") })).clicked() {
                        cloud.sign_in(ui.ctx(), &self.fields[0].clone(), &self.fields[1].clone(), &self.fields[3].clone());
                        self.fields[3].clear(); // codes are single-use; the password stays for the code step
                    }
                    if ui.add(egui::Link::new(RichText::new(crate::i18n::t("Forgot password?")).small().color(theme::group_arrange()))).clicked() {
                        cloud.open_web(ui.ctx(), "/signin/?forgot");
                    }
                });
                if self.gate {
                    ui.add_space(4.0);
                    let text = if Cloud::web() { format!("{app} online needs an account: a free one is enough, and your work is kept for you.") } else { i18n::tf("The desktop app needs a {app} Pro account (it keeps working offline for 14 days after each sign-in check).", &[("app", &app)]) };
                    ui.label(RichText::new(text).color(theme::text_dim()).small());
                }
            }
        };
        if gate {
            // blocking: nothing behind it reacts until signed in / licensed
            widgets::Dialog::new(title.clone()).id("account").width(380.0).show(ctx, body);
        } else {
            widgets::Dialog::new(title.clone()).id("account").open(&mut open).close_footer().width(380.0).show(ctx, body);
        }
        if !open {
            self.open = false;
            self.reason.clear();
        }
    }
}

/// The first letter or digit of the account's address, upper case: what the bar button's circle shows.
fn initial(email: &str) -> String {
    email.chars().find(|c| c.is_alphanumeric()).map_or("?".into(), |c| c.to_uppercase().to_string())
}

/// The account button of the mode bar, the same in every app (GWorkshop app standard, top bar): signed out a person
/// and "Sign in"; signed in the address's initial in a 20 px circle, with a "Pro" tag for Pro and founders. The click
/// is the caller's: open the account box.
pub fn bar_button(ui: &mut egui::Ui, cloud: &Cloud) -> egui::Response {
    use crate::widgets::TipExt;
    const DOT: f32 = 20.0;
    const PAD: f32 = 5.0;
    let user = cloud.user.as_ref();
    let pro = user.is_some() && cloud.paying();
    let text = match user {
        None => i18n::t("Sign in"),
        Some(_) if pro => "Pro",
        Some(_) => "",
    };
    let size = if pro { 10.0 } else { 12.0 };
    let galley = (!text.is_empty()).then(|| ui.painter().layout_no_wrap(text.to_owned(), theme::font(size), theme::text_dim()));
    // the Pro tag has its own 4 px of room either side of the word
    let tw = galley.as_ref().map_or(0.0, |g| 4.0 + g.size().x + if pro { 8.0 } else { 0.0 });
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(DOT + tw + PAD * 2.0, DOT + PAD * 2.0), egui::Sense::click());
    let (name, tip) = match user {
        None => (i18n::t("Sign in").to_string(), i18n::t("Sign in or create a free account").to_string()),
        Some(u) => (i18n::t("Account").to_string(), i18n::tf("Signed in as {email}", &[("email", &u.email)])),
    };
    let resp = resp.tip(tip);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &name));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = ui.painter();
    let bg = if resp.is_pointer_button_down_on() { theme::raised_down() } else if resp.hovered() { theme::raised_hover() } else { egui::Color32::TRANSPARENT };
    p.rect_filled(rect, 4.0, bg);
    let c = egui::pos2(rect.left() + PAD + DOT / 2.0, rect.center().y);
    let ink = if resp.hovered() { theme::text() } else { theme::text_dim() };
    match user {
        Some(u) => {
            p.circle_filled(c, DOT / 2.0, theme::accent());
            p.text(c, egui::Align2::CENTER_CENTER, initial(&u.email), egui::FontId::new(11.0, widgets::bold_family()), theme::ON_ACCENT);
        }
        None => {
            // a person: head and shoulders
            p.circle_filled(c + egui::vec2(0.0, -3.5), 3.5, ink);
            let shoulders: Vec<egui::Pos2> = (0..=12).map(|i| {
                let a = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                c + egui::vec2(6.5 * a.cos(), 8.0 + 6.0 * a.sin())
            }).collect();
            p.add(egui::Shape::convex_polygon(shoulders, ink, egui::Stroke::NONE));
        }
    }
    if let Some(g) = galley {
        let at = egui::pos2(c.x + DOT / 2.0 + 4.0 + if pro { 4.0 } else { 0.0 }, rect.center().y - g.size().y / 2.0);
        if pro {
            let tag = egui::Rect::from_min_size(at, g.size()).expand2(egui::vec2(4.0, 1.0));
            p.rect(tag, 3.0, egui::Color32::TRANSPARENT, egui::Stroke::new(1.0, theme::accent()), egui::StrokeKind::Inside);
        }
        p.galley(at, g, if pro { theme::accent() } else { ink });
    }
    resp
}

#[cfg(test)]
mod bar_tests {
    #[test]
    fn the_circle_shows_the_first_letter_of_the_address() {
        assert_eq!(super::initial("sam@example.com"), "S");
        assert_eq!(super::initial("_7up@example.com"), "7");
        assert_eq!(super::initial(""), "?");
    }
}
