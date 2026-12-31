use super::*;

struct Tab {
    id: u64,
    target: String,
    session: String,
    title: String,
    url: String,
    restoring_url: bool,
    restoring_nav: bool,
}

pub(super) struct Tabs {
    pages: Vec<Tab>,
    next: u64,
    opening: Option<Vec<(String, String)>>,
    pub(super) viewport: (u32, u32),
    pub(super) scale: f32,
    pub(super) visible: bool,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            next: 1,
            opening: None,
            viewport: (1100, 800),
            scale: 1.0,
            visible: true,
        }
    }
}

impl Driver {
    pub(super) fn active_id(&self) -> u64 {
        self.tabs
            .pages
            .iter()
            .find(|p| p.session == self.session)
            .map_or(0, |p| p.id)
    }

    pub(super) fn tab_info(&self) -> Vec<TabInfo> {
        self.tabs
            .pages
            .iter()
            .map(|p| TabInfo {
                id: p.id,
                title: p.title.clone(),
                url: p.url.clone(),
            })
            .collect()
    }

    pub(super) fn update_target(&mut self, info: &Value) {
        let url = info["url"].as_str().unwrap_or_default();
        let permitted = self.permitted(url)
            || (self.standalone
                && info["targetId"] != self.target
                && browser::origin(url).is_some());
        if let Some(page) = self
            .tabs
            .pages
            .iter_mut()
            .find(|p| p.target == info["targetId"])
        {
            if page.restoring_url && url == "about:blank" {
                return;
            }
            page.restoring_url = false;
            if permitted {
                page.url = url.to_owned();
                page.title = info["title"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(100)
                    .collect();
            } else {
                page.url.clear();
                page.title.clear();
            }
            self.refresh_panel(false);
        }
    }

    pub(super) fn attached(&mut self, args: &Value) -> Result<()> {
        let target = args["targetInfo"]["targetId"]
            .as_str()
            .ok_or(Failure::Protocol)?;
        if target == self.target || self.tabs.pages.iter().any(|p| p.target == target) {
            return Ok(());
        }
        const MAX_PENDING_TARGETS: usize = 16;
        if let Some(opening) = &mut self.tabs.opening
            && opening.len() < MAX_PENDING_TARGETS
        {
            let session = args["sessionId"].as_str().ok_or(Failure::Protocol)?;
            opening.push((target.into(), session.into()));
        } else {
            if let Some(url) = args["targetInfo"]["url"]
                .as_str()
                .filter(|url| browser::origin(url).is_some())
            {
                let url = url.to_owned();
                self.display.0.send_modify(|state| {
                    state.popup_blocked = Some(url);
                    state.notice = Some("Pop-up blocked.".into());
                });
            } else {
                self.display
                    .0
                    .send_modify(|state| state.notice = Some("Pop-up blocked.".into()));
            }
            self.send("Target.closeTarget", json!({"targetId":target}))?;
        }
        Ok(())
    }

    pub(super) fn owns(&self, session: &Value) -> bool {
        self.tabs.pages.iter().any(|p| p.session == *session)
    }

    pub(super) fn add_tab(&mut self) -> Result<()> {
        let id = self.tabs.next;
        self.tabs.next += 1;
        self.add_tab_with_meta(id, String::new(), String::new(), true)
    }

    pub(super) fn add_tab_with_meta(
        &mut self,
        id: u64,
        url: String,
        title: String,
        show: bool,
    ) -> Result<()> {
        let restoring_url = !url.is_empty();
        let restoring_nav = browser::origin(&url).is_some();
        self.tabs.pages.push(Tab {
            id,
            target: self.target.clone(),
            session: self.session.clone(),
            url,
            title,
            restoring_url,
            restoring_nav,
        });
        if id >= self.tabs.next {
            self.tabs.next = id + 1;
        }
        if let Some(loan) = &mut self.loan {
            loan.agent_tabs.insert(id);
        }
        self.call("Page.enable", json!({}))?;
        self.call(
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":true}),
        )?;
        self.call(
            "Fetch.enable",
            json!({"patterns":[{"resourceType":"Document","requestStage":"Request"}]}),
        )?;
        self.call("Runtime.runIfWaitingForDebugger", json!({}))?;
        if show { self.show_tab() } else { Ok(()) }
    }

    pub(super) fn show_tab(&mut self) -> Result<()> {
        self.document = None;
        self.refresh_panel(true);
        self.call("Page.bringToFront", json!({}))?;
        self.resize_page()?;
        if self.tabs.visible {
            self.start_frames()?;
        }
        Ok(())
    }

    pub(super) fn start_frames(&mut self) -> Result<()> {
        let max_w =
            ((self.tabs.viewport.0 as f32 * self.tabs.scale).round() as u32).clamp(320, 3840);
        let max_h =
            ((self.tabs.viewport.1 as f32 * self.tabs.scale).round() as u32).clamp(200, 2160);
        self.call(
            "Page.startScreencast",
            json!({"format":"png","maxWidth":max_w,"maxHeight":max_h}),
        )?;
        Ok(())
    }

    pub(super) fn new_tab(&mut self) -> Result<()> {
        let id = self.tabs.next;
        self.tabs.next += 1;
        self.new_tab_with_meta(id, String::new(), String::new(), true)
    }

    pub(super) fn new_tab_with_meta(
        &mut self,
        id: u64,
        url: String,
        title: String,
        show: bool,
    ) -> Result<()> {
        self.tabs.opening = Some(Vec::new());
        self.sent = true;
        let created = self.call("Target.createTarget", json!({"url":"about:blank"}));
        let result = created.and_then(|reply| {
            let target = reply["targetId"].as_str().ok_or(Failure::Protocol)?;
            loop {
                let opening = self.tabs.opening.as_mut().unwrap();
                if let Some(index) = opening.iter().position(|(id, _)| id == target) {
                    return Ok(opening.remove(index));
                }
                self.pump_for(CANCEL_POLL)?;
            }
        });
        for (target, _) in self.tabs.opening.take().unwrap() {
            self.send("Target.closeTarget", json!({"targetId":target}))?;
        }
        let (target, session) = result?;
        self.applied = true;
        if show && self.tabs.visible {
            self.call("Page.stopScreencast", json!({}))?;
        }
        self.target = target;
        self.session = session;
        self.add_tab_with_meta(id, url, title, show)
    }

    pub(super) fn restore_tabs(&mut self, plan: &RestorePlan) -> Result<()> {
        let Some(first) = plan.tabs.first() else {
            self.add_tab()?;
            self.call(
                "Target.setDiscoverTargets",
                json!({"discover":true,"filter":[{"type":"page"}]}),
            )?;
            self.call("Target.setAutoAttach",json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,"filter":[{"type":"page"}]}))?;
            return Ok(());
        };
        let next_id = plan
            .tabs
            .iter()
            .map(|tab| tab.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.tabs.next = next_id;
        self.add_tab_with_meta(first.id, first.url.clone(), first.title.clone(), false)?;
        self.call(
            "Target.setDiscoverTargets",
            json!({"discover":true,"filter":[{"type":"page"}]}),
        )?;
        self.call("Target.setAutoAttach",json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,"filter":[{"type":"page"}]}))?;
        for saved in &plan.tabs[1..] {
            self.new_tab_with_meta(saved.id, saved.url.clone(), saved.title.clone(), false)?;
        }
        let active_id = if self.tabs.pages.iter().any(|tab| tab.id == plan.active_tab) {
            plan.active_tab
        } else {
            first.id
        };
        let mut active_info = None;
        let bg_navigations: Vec<(String, String)> = self
            .tabs
            .pages
            .iter()
            .filter_map(|page| {
                if page.id == active_id {
                    active_info =
                        Some((page.target.clone(), page.session.clone(), page.url.clone()));
                    None
                } else if browser::origin(&page.url).is_some() {
                    Some((page.session.clone(), page.url.clone()))
                } else {
                    None
                }
            })
            .collect();
        for (session, url) in bg_navigations {
            let _ = self.send_to("Page.navigate", json!({"url":url}), &json!(session));
        }
        let Some((target, session, active_url)) = active_info else {
            return Err(Failure::Protocol);
        };
        self.target = target;
        self.session = session;
        self.show_tab()?;
        if browser::origin(&active_url).is_some() {
            let _ = self.call("Page.navigate", json!({"url":active_url}));
        }
        Ok(())
    }

    pub(super) fn clear_restoring_nav(&mut self) {
        if let Some(page) = self
            .tabs
            .pages
            .iter_mut()
            .find(|page| page.session == self.session)
        {
            page.restoring_nav = false;
        }
    }

    pub(super) fn consume_restoring_nav(&mut self, frame_url: &str) -> bool {
        if frame_url.is_empty() || frame_url == "about:blank" {
            return false;
        }
        self.tabs
            .pages
            .iter_mut()
            .find(|page| page.session == self.session)
            .is_some_and(|page| {
                if page.restoring_nav {
                    page.restoring_nav = false;
                    true
                } else {
                    false
                }
            })
    }

    pub(super) fn switch_tab(&mut self, id: u64) -> Result<()> {
        if !self.tab_accessible(id) {
            return Err(Failure::Denied);
        }
        let tab = self
            .tabs
            .pages
            .iter()
            .find(|tab| tab.id == id)
            .ok_or(Failure::Stale)?;
        if self.session == tab.session {
            return Ok(());
        }
        let (target, session) = (tab.target.clone(), tab.session.clone());
        if self.tabs.visible {
            self.call("Page.stopScreencast", json!({}))?;
        }
        self.session = session;
        self.target = target;
        self.show_tab()
    }

    pub(super) fn close_tab(&mut self, id: u64) -> Result<()> {
        if !self.tab_accessible(id) {
            return Err(Failure::Denied);
        }
        if self.tabs.pages.len() <= 1
            || self
                .loan
                .as_ref()
                .is_some_and(|loan| Some(id) == loan.shared_tab || loan.agent_tabs.len() <= 1)
        {
            return Err(Failure::TabLimit);
        }
        let index = self
            .tabs
            .pages
            .iter()
            .position(|p| p.id == id)
            .ok_or(Failure::Stale)?;
        if self.active_id() == id {
            let next = self
                .tabs
                .pages
                .iter()
                .enumerate()
                .filter(|(i, p)| *i != index && self.tab_accessible(p.id))
                .min_by_key(|(i, _)| i.abs_diff(index))
                .map(|(_, p)| p.id)
                .ok_or(Failure::TabLimit)?;
            self.switch_tab(next)?;
        }
        let target = self.tabs.pages[index].target.clone();
        self.sent = true;
        let response = self.call("Target.closeTarget", json!({"targetId":target}))?;
        if response["success"] != true {
            return Err(Failure::Protocol);
        }
        self.tabs.pages.retain(|p| p.id != id);
        if let Some(loan) = &mut self.loan {
            loan.agent_tabs.remove(&id);
        }
        self.applied = true;
        self.refresh_panel(false);
        Ok(())
    }

    pub(super) fn detached(&mut self, session: &Value) -> Result<()> {
        if *session == self.session {
            return Err(Failure::Closed);
        }
        let removed: Vec<u64> = self
            .tabs
            .pages
            .iter()
            .filter(|p| p.session == *session)
            .map(|p| p.id)
            .collect();
        self.tabs.pages.retain(|p| p.session != *session);
        if let Some(loan) = &mut self.loan {
            for id in removed {
                loan.agent_tabs.remove(&id);
            }
        }
        self.refresh_panel(false);
        Ok(())
    }
}
