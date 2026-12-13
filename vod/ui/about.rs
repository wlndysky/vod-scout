//! VOD Scout product and speech model information.

use craft::theme::Variant;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::Prompt;
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::sections::{DialogRole, FooterButton};

use crate::FilmcraftApp;

const MODEL_LICENSE: &str = "https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE";

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> bool {
    let id = ui.make_persistent_id("vod-about-models");
    let mut models = ui.data_mut(|data| data.get_temp::<bool>(id).unwrap_or_default());
    let mut open = true;
    let mut license = false;
    let no_models = app.holds.credits_empty;
    let out = Prompt::new(tl!("About VOD Scout"), "VOD Scout")
        .automation_key("about")
        .opened(Bind::bound(&mut open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")])
        .extras(|ui| {
            Row::new().show(ui, |ui, _| {
                for (value, key, label) in [(false, "about.tab.about", tl!("About")), (true, "about.tab.models", tl!("Models"))] {
                    let variant = if models == value { Variant::PRIMARY } else { Variant::GHOST };
                    if Button::new(label).variant(variant).automation_key(key).show(ui).clicked() {
                        models = value;
                    }
                }
            });
            Stack::new().show(ui, |ui, _| {
                if models {
                    if no_models {
                        Text::new(tl!("No model credits were built into this copy.")).show(ui);
                    } else {
                        Text::new(tl!("Speech recognition")).show(ui);
                        Text::new(tl!("SenseVoice Small by Tongyi Lab, Alibaba Group (FunAudioLLM), under the FunASR Model License; ONNX export by the sherpa-onnx project.")).show(ui);
                        if Button::new(tl!("FunASR Model License")).variant(Variant::GHOST).automation_key("about.models.license").show(ui).clicked() {
                            license = true;
                        }
                        Text::new(tl!("Runs on ONNX Runtime by Microsoft, under the MIT License.")).show(ui);
                    }
                } else {
                    Text::new(crate::os_window::display_version()).shade(Shade::Muted).show(ui);
                    Text::new(tl!("Finds the moments in livestream recordings worth clipping.")).show(ui);
                    Text::new(tl!("Based on FilmCraft.")).show(ui);
                }
            });
        })
        .show(ui);
    if license {
        crate::links::open(app, ui.ctx(), MODEL_LICENSE);
    }
    let staying = open && out.closed.is_none() && out.picked.is_none();
    ui.data_mut(|data| data.insert_temp(id, staying && models));
    staying
}
