use crate::services::automation::Workflow;
use crate::{app::Update, layout::*};
use serde_json::{Value, json};

impl Desktop {
    fn dispatch_automation(&mut self, request: Value, cx: &mut Context<Self>) {
        let host = self.connection.0.clone();
        let channel = self.channel.clone();
        self.automation_result = "Running…".into();
        self.runtime.spawn(async move {
            let output = match host.execute(request, None).await {
                Ok(answer) => serde_json::to_string_pretty(&answer).unwrap_or_default(),
                Err(err) => err.to_string(),
            };
            let _ = channel.send(Update::Automation(output)).await;
        });
        cx.notify();
    }

    fn workflow_controls(
        &self,
        section: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let automation = &self.connection.0.automation;
        let enabled = automation.enabled();
        let jobs = automation.workflows();
        section
            .child(muted("Workflows"))
            .child(muted("Save a prompt for the current conversation. It uses that workspace’s permissions. A matching name replaces the saved workflow."))
            .child(Input::new(&self.fields.workflow_name).small())
            .child(Input::new(&self.fields.workflow_prompt).small())
            .child(Input::new(&self.fields.workflow_minutes).small())
            .child(button("save-workflow","Save workflow").on_click(cx.listener(|this,_,_,cx|{
                let save=||->anyhow::Result<()>{
                    let key=this.selected.clone().ok_or_else(||anyhow::anyhow!("Open a saved conversation first."))?;
                    let interval=this.fields.workflow_minutes.read(cx).value();
                    let minutes=if interval.trim().is_empty(){0}else{interval.trim().parse()?};
                    let job=Workflow::new(this.fields.workflow_name.read(cx).value().trim().into(),key,this.fields.workflow_prompt.read(cx).value().to_string(),minutes)?;
                    this.connection.0.automation.save(job)
                };
                this.automation_result=save().map_or_else(|e|e.to_string(),|_|"Workflow saved.".into());
                cx.notify();
            })))
            .children(jobs.into_iter().enumerate().map(|(i,j)|{
                let repeat=if j.minutes==0{"Manual".into()}else{format!("Every {} min",j.minutes)};
                let name=j.name.clone();
                div().flex().flex_col().gap_1()
                    .child(format!("{} · {}",j.name,repeat))
                    .child(muted(format!("{} / {} · {}",j.key.session,j.key.branch,j.status)))
                    .child(muted(j.prompt))
                    .child(div().flex().gap_2()
                        .child(button(("run-workflow",i),"Run now").on_click(cx.listener(move|this,_,_,cx|{
                            this.dispatch_automation(json!({"type":"run_workflow","name":name}),cx);
                        })))
                        .child(button(("remove-workflow",i),"Remove").on_click(cx.listener(move|this,_,_,cx|{
                            this.automation_result=this.connection.0.automation.remove(&j.name).map_or_else(|e|e.to_string(),|_|"Workflow removed.".into());
                            cx.notify();
                        }))))
            }))
            .child(button("stop-background","Stop background processes").on_click(cx.listener(|this,_,_,cx|{
                let service=this.connection.0.service.clone();
                this.runtime.spawn_blocking(move|| service.stop_background());
                cx.notify();
            })))
            .child(button("quit-optimal","Quit Optimal").on_click(cx.listener(|_,_,_,cx|cx.quit())))
            .child(muted("Local API"))
            .child(muted("Anyone with this key can access conversations and approve requests, including their own. Keep the key private. Disabling the API revokes it."))
            .child(button("automation-api",if enabled{"Disable API and revoke key"}else{"Enable API and copy key"}).on_click(cx.listener(|this,_,_,cx|{
                let host=&this.connection.0;
                if host.automation.enabled(){
                    host.automation.disable();
                    this.automation_result="API disabled. Key revoked.".into();
                }else{
                    let _runtime=this.runtime.enter();
                    this.automation_result=match host.enable(){
                        Ok(key)=>{
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(key));
                            format!("Key copied. Clear clipboard history after saving it. Endpoint: {}",optimal_runtime::service::Endpoint::for_user(&format!("api-{}",host.instance)).unwrap().pipe_name())
                        }
                        Err(e)=>e.to_string()
                    };
                }
                cx.notify();
            })))
    }

    pub(super) fn automation_panel(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let section = div()
            .id("automation-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2();
        let section = self.workflow_controls(section, cx);
        let section = section
            .child(muted("Session tools"))
            .child(
                button("backup-db", "Back up conversations").on_click(cx.listener(
                    |this, _, _, cx| {
                        let path = this.connection.0.directory.join(format!(
                            "backup-{}.sqlite",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs()
                        ));
                        this.dispatch_automation(json!({"type":"backup","destination":path}), cx);
                    },
                )),
            )
            .child(
                button("recover-db", "Recover interrupted sessions").on_click(cx.listener(
                    |this, _, _, cx| this.dispatch_automation(json!({"type":"recover"}), cx),
                )),
            )
            .child(button("run-demo", "Run offline demo").on_click(
                cx.listener(|this, _, _, cx| this.dispatch_automation(json!({"type":"demo"}), cx)),
            ))
            .child(
                button("run-diagnostics", "Run diagnostics").on_click(cx.listener(
                    |this, _, _, cx| this.dispatch_automation(json!({"type":"diagnostics"}), cx),
                )),
            );
        let section = section
            .child(muted("Advanced request · JSON"))
            .child(Input::new(&self.fields.operation).small())
            .child(
                button("execute-advanced", "Run request").on_click(cx.listener(
                    |this, _, _, cx| match serde_json::from_str(
                        &this.fields.operation.read(cx).value(),
                    ) {
                        Ok(body) => this.dispatch_automation(body, cx),
                        Err(e) => {
                            this.automation_result = e.to_string();
                            cx.notify();
                        }
                    },
                )),
            );
        panel(width)
            .child(
                panel_header("Automation").child(button("automation-back", "Back").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.automation_open = false;
                        cx.notify();
                    }),
                )),
            )
            .when(!self.automation_result.is_empty(), |p| {
                p.child(
                    div()
                        .id("automation-output")
                        .max_h(px(150.))
                        .overflow_y_scroll()
                        .p_3()
                        .child(muted(
                            self.automation_result
                                .chars()
                                .take(5000)
                                .collect::<String>(),
                        )),
                )
            })
            .child(section)
    }
}
