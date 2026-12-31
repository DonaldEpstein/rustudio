//! CollisionFidelity and CollisionPrecision set in the editor: by Properties,
//! a script, a plugin or a tool.
//!
//! Files and Team Create don't have them. Roblox reads them back from a part's
//! collision data (PhysicalConfigData) and collides with that, so the data is
//! made again here, in the undo step that set the value. The two properties
//! themselves only stay on the part until then.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

use rbx_dom_weak::types::{Ref, SharedString, Variant};
use rbx_dom_weak::{Instance, Ustr};
use rustudio_core::assets::Fetch;
use rustudio_core::collision_data::stored_fidelity;
use rustudio_core::doc::{self, Document, Mark, Marks, Reader};
use rustudio_core::{mesh, ukey};
use rustudio_physics::physics_mesh::{encode_block, stored_config, FIDELITY_BOX, FIDELITY_TUNABLE};

/// The parts with a value set whose data isn't made yet.
#[derive(Default)]
pub(crate) struct CollisionEdits {
    doc_id: u64,
    parts: Vec<Ref>,
    /// What a worker is making: splitting a big mesh takes a second.
    making: Option<(Shape, Receiver<Option<Data>>)>,
    /// None: the mesh can't be read.
    made: HashMap<Shape, Option<Data>>,
}

/// What a part stores for a value.
type Data = Vec<(Ustr, Variant)>;

/// Parts alike in these share their data.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Shape {
    mesh: String,
    /// InitialSize, where the part has one.
    size: Option<[u32; 3]>,
    fidelity: u32,
    precision: u32,
}

impl Shape {
    fn data(&self, mesh: &[u8]) -> Option<Data> {
        let mesh = mesh::parse(mesh).ok()?;
        let extent = mesh::initial_size(&mesh)?;
        let size = self.size.map_or(extent, |s| glam::Vec3::from_array(s.map(f32::from_bits)));
        Some(stored_config(&mesh, size, self.fidelity, f32::from_bits(self.precision)).dom_properties().into())
    }
}

fn value_keys() -> [Ustr; 2] {
    [ukey!("CollisionFidelity"), ukey!("CollisionPrecision")]
}

fn is_set(inst: &Instance) -> bool {
    doc::is_a(&inst.class, "TriangleMeshPart") && value_keys().iter().any(|key| inst.properties.contains_key(key))
}

/// The CollisionFidelity and CollisionPrecision `inst` is to have: those set on
/// it, else its data's. Precision is as the data keeps it, in steps of 1/255.
pub(crate) fn wanted(doc: &Document, inst: &Instance) -> (u32, f32) {
    let (stored, stored_precision) = stored_fidelity(doc, inst).unwrap_or_default();
    let [fidelity, precision] = value_keys().map(|key| inst.properties.get(&key));
    let fidelity = if let Some(Variant::Enum(e)) = fidelity { e.to_u32() } else { stored };
    let precision = match precision {
        Some(Variant::Float32(p)) => p.max(0.0).min(1.0),
        _ if stored == FIDELITY_TUNABLE => stored_precision,
        // An estimate: Studio 0.751 starts most parts at 1 too, but works out
        // a lower value for some from their size.
        _ => 1.0,
    };
    (fidelity, (precision * 255.0).round() / 255.0)
}

fn mesh_uri(doc: &Document, r: Ref) -> Option<String> {
    if doc.class_of(r)? == "MeshPart" {
        crate::properties::mesh_uri(doc, r)
    } else {
        mesh::union_mesh(doc, r).map(|asset| asset.id)
    }
}

impl crate::app::Editor {
    pub(crate) fn has_collision_edits(&self) -> bool {
        !self.collision_edits.parts.is_empty()
    }

    /// Makes the collision data of the parts whose value was set. Each frame
    /// applies what is ready; a save waits for `all` that is on this machine.
    pub(crate) fn settle_collision_data(&mut self, all: bool) {
        if self.game.play.is_some() {
            return;
        }
        let doc = &mut self.game.doc;
        let edits = &mut self.collision_edits;
        if edits.doc_id != doc.id {
            *edits = CollisionEdits { doc_id: doc.id, ..Default::default() };
        }
        // (All: a place just opened. Nothing was set in it yet.)
        if let Marks::Some(marks) = doc.marks_for(Reader::CollisionData) {
            for mark in marks {
                match mark {
                    Mark::Prop(r, _) => edits.parts.push(r),
                    Mark::Tree(r) => {
                        let set = |r: &Ref| doc.dom.get_by_ref(*r).is_some_and(is_set);
                        edits.parts.extend(doc.subtree(r).into_iter().filter(set));
                    }
                }
            }
        }
        if let Some((shape, worker)) = edits.making.take() {
            let made = if all { worker.recv().map_err(|_| TryRecvError::Disconnected) } else { worker.try_recv() };
            if made == Err(TryRecvError::Empty) {
                edits.making = Some((shape, worker));
            } else {
                edits.made.insert(shape, made.ok().flatten());
            }
        }
        let folder = doc.path.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        let mut warnings = Vec::new();
        for r in std::mem::take(&mut edits.parts) {
            let Some(inst) = doc.dom.get_by_ref(r).filter(|i| is_set(i)) else { continue };
            let (fidelity, precision) = wanted(doc, inst);
            let is_stored = stored_fidelity(doc, inst)
                .is_some_and(|stored| stored.0 == fidelity && (fidelity != FIDELITY_TUNABLE || stored.1 == precision));
            if !is_stored {
                let size = match inst.properties.get(&ukey!("InitialSize")) {
                    Some(Variant::Vector3(v)) => Some([v.x, v.y, v.z]).filter(|v| v.iter().all(|x| *x > 0.0)),
                    _ => None,
                };
                let shape = Shape {
                    mesh: mesh_uri(doc, r).unwrap_or_default(),
                    size: size.map(|s| s.map(f32::to_bits)),
                    fidelity,
                    precision: precision.to_bits(),
                };
                if !edits.made.contains_key(&shape) {
                    if edits.making.is_some() {
                        edits.parts.push(r);
                        continue;
                    }
                    let mesh = match rustudio_core::assets::cached_bytes(&shape.mesh, folder.as_deref()) {
                        Some(bytes) => Fetch::Ready(bytes.into()),
                        None => match rustudio_core::assets::cloud_asset_ref(&shape.mesh) {
                            Some(asset) => self.game.assets.fetch(asset),
                            None => Fetch::Unavailable("no mesh".into()),
                        },
                    };
                    match mesh {
                        Fetch::Ready(mesh) if all || cfg!(target_arch = "wasm32") => {
                            let data = shape.data(&mesh);
                            edits.made.insert(shape.clone(), data);
                        }
                        Fetch::Ready(mesh) => {
                            let (send, worker) = channel();
                            edits.making = Some((shape.clone(), worker));
                            let work = move || drop(send.send(shape.data(&mesh)));
                            if let Err(e) = std::thread::Builder::new().name("collision-data".into()).spawn(work) {
                                log::warn!("collision data: {e}");
                            }
                            edits.parts.push(r);
                            continue;
                        }
                        // A box needs no mesh.
                        _ if fidelity == FIDELITY_BOX => {
                            let block = Variant::SharedString(SharedString::new(encode_block()));
                            edits.made.insert(shape.clone(), Some(vec![(ukey!("PhysicalConfigData"), block)]));
                        }
                        Fetch::Unavailable(_) => {
                            edits.made.insert(shape.clone(), None);
                        }
                        Fetch::Pending => {
                            if all {
                                warnings.push(format!("{}: its mesh is still downloading, so this save doesn't have its new CollisionFidelity", inst.name));
                            }
                            edits.parts.push(r);
                            continue;
                        }
                    }
                }
                if let Some(data) = &edits.made[&shape] {
                    let cause = value_keys().into_iter().find(|key| inst.properties.contains_key(key));
                    doc.amend_props(None, r, cause.expect("is_set"), data.clone());
                } else {
                    // Studio 0.751 leaves the value alone too.
                    warnings.push(format!("{}: its mesh can't be loaded, so its CollisionFidelity doesn't change", inst.name));
                }
            }
            if let Some(inst) = doc.dom.get_by_ref_mut(r) {
                for key in value_keys() {
                    inst.properties.remove(&key);
                }
            }
        }
        if edits.parts.is_empty() {
            edits.made.clear();
        }
        for warning in warnings {
            self.warn(warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::types::{ContentId, Enum};
    use rbx_dom_weak::{ustr, InstanceBuilder};
    use rustudio_physics::physics_mesh::{
        self, Geometry, Pieces, FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_PRECISE,
    };

    use super::*;

    const MESH: &str = "rbxtemp://test-collision-data-lprism";

    /// An editor on a saved place with an L-shaped MeshPart and an L-shaped
    /// union, both at Default, and a second MeshPart nobody changes.
    fn editor(ctx: &egui::Context) -> (crate::app::RustudioApp, [Ref; 2]) {
        let bytes = rustudio_physics::collision::l_prism_obj().into_bytes();
        let shape = mesh::parse(&bytes).unwrap();
        rustudio_core::assets::register_generated(MESH, bytes);
        let size = mesh::initial_size(&shape).unwrap();
        let data = stored_config(&shape, size, FIDELITY_DEFAULT, 1.0).dom_properties();
        let part = |class: &str, name: &str| {
            let size = Variant::Vector3(rustudio_core::math::rv3(size));
            let part = InstanceBuilder::new(class).with_name(name).with_property("InitialSize", size.clone()).with_property("Size", size);
            data.iter().cloned().fold(part, |part, (name, value)| part.with_property(name, value))
        };
        let mesh_part = |name| part("MeshPart", name).with_property("MeshId", Variant::ContentId(ContentId::from(MESH)));
        let solid = SharedString::new(mesh::encode_csgmdl_v5_from_mesh(&shape).unwrap());
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.insert(ws, mesh_part("Mesh"));
        doc.insert(ws, mesh_part("Other"));
        doc.insert(ws, part("UnionOperation", "Union").with_property("MeshData2", Variant::SharedString(solid)));

        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(ctx, None, None, None, harness, false);
        app.ed.game.doc = reopened(&doc, false);
        app.ed.settle_collision_data(false);
        let parts = ["Mesh", "Union"].map(|name| find(&app.ed.game.doc, name));
        (app, parts)
    }

    fn reopened(doc: &Document, xml: bool) -> Document {
        Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "saved".into()).unwrap()
    }

    fn find(doc: &Document, name: &str) -> Ref {
        doc.find_named(doc.workspace().unwrap(), name).unwrap()
    }

    fn set(ed: &mut crate::app::Editor, r: Ref, name: &str, value: Variant) {
        ed.game.doc.set_props(&format!("Set {name}"), vec![(r, ustr(name), value)], None);
        ed.settle_collision_data(true);
    }

    fn fidelity(doc: &Document, r: Ref) -> u32 {
        let Some(Variant::Enum(e)) = doc.prop(r, "CollisionFidelity") else { panic!("no CollisionFidelity") };
        e.to_u32()
    }

    fn precision(doc: &Document, r: Ref) -> f32 {
        let Some(Variant::Float32(p)) = doc.prop(r, "CollisionPrecision") else { panic!("no CollisionPrecision") };
        p
    }

    fn pieces(doc: &Document, r: Ref) -> std::sync::Arc<Pieces> {
        let Some(Geometry::Pieces(pieces)) = physics_mesh::of_part(doc, r) else { panic!("a box") };
        pieces
    }

    #[test]
    fn a_set_fidelity_is_there_when_the_place_is_opened_again() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        for value in [FIDELITY_HULL, FIDELITY_BOX, FIDELITY_PRECISE, FIDELITY_TUNABLE, FIDELITY_DEFAULT] {
            for (r, name) in parts.into_iter().zip(["Mesh", "Union"]) {
                set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(value)));
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    let r = find(&saved, name);
                    assert_eq!(fidelity(&saved, r), value, "{name}, xml: {xml}");
                    // What the game collides with.
                    if value == FIDELITY_BOX {
                        assert!(matches!(physics_mesh::of_part(&saved, r), Some(Geometry::Block)), "{name}, xml: {xml}");
                    } else {
                        let pieces = pieces(&saved, r);
                        assert_eq!(pieces.fidelity, value, "{name}, xml: {xml}");
                        assert_eq!(pieces.hulls.len() == 1, value == FIDELITY_HULL, "{name} at {value}, xml: {xml}");
                    }
                    assert_eq!(fidelity(&saved, find(&saved, "Other")), FIDELITY_DEFAULT);
                }
            }
        }
    }

    #[test]
    fn precision_of_a_tunable_part_is_saved_and_changes_its_pieces() {
        let (mut app, [part, _]) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        // (as observed in Studio 0.751: only Tunable parts have one)
        set(ed, part, "CollisionPrecision", Variant::Float32(0.5));
        assert_eq!((fidelity(&ed.game.doc, part), precision(&ed.game.doc, part)), (FIDELITY_DEFAULT, 0.0));

        set(ed, part, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_TUNABLE)));
        let most = pieces(&ed.game.doc, part).hulls.len();
        assert!(most > 1);
        for (value, stored) in [(0.0, 0.0), (0.5, 128.0 / 255.0), (5.0, 1.0)] {
            set(ed, part, "CollisionPrecision", Variant::Float32(value));
            for xml in [false, true] {
                let saved = reopened(&ed.game.doc, xml);
                let r = find(&saved, "Mesh");
                assert_eq!((fidelity(&saved, r), precision(&saved, r)), (FIDELITY_TUNABLE, stored), "xml: {xml}");
            }
            let count = pieces(&ed.game.doc, part).hulls.len();
            assert!(if value == 0.0 { count == 1 } else { count <= most }, "{count} at {value}");
        }
        assert_eq!(pieces(&ed.game.doc, part).hulls.len(), most);
    }

    #[test]
    fn undo_takes_the_collision_data_back_with_the_value() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        for r in parts {
            let data = |doc: &Document| doc.prop(r, "PhysicalConfigData");
            let (before, steps) = (data(&ed.game.doc), ed.game.doc.undo_len());
            set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_HULL)));
            let after = data(&ed.game.doc);
            assert_ne!(before, after);
            assert_eq!(ed.game.doc.undo_len(), steps + 1);
            ed.game.doc.undo();
            ed.settle_collision_data(false);
            assert_eq!((fidelity(&ed.game.doc, r), data(&ed.game.doc)), (FIDELITY_DEFAULT, before));
            ed.game.doc.redo();
            ed.settle_collision_data(false);
            assert_eq!((fidelity(&ed.game.doc, r), data(&ed.game.doc)), (FIDELITY_HULL, after));
        }
    }

    /// Frames go on while the data is made; the parts get it when it is there.
    #[test]
    fn frames_finish_the_data_of_every_part() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let other = find(&ed.game.doc, "Other");
        let precise = Variant::Enum(Enum::from_u32(FIDELITY_PRECISE));
        let sets = parts.into_iter().chain([other]).map(|r| (r, ustr("CollisionFidelity"), precise.clone())).collect();
        ed.game.doc.set_props("Set CollisionFidelity", sets, None);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        ed.settle_collision_data(false);
        while ed.has_collision_edits() {
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(5));
            ed.settle_collision_data(false);
        }
        let saved = reopened(&ed.game.doc, false);
        for name in ["Mesh", "Union", "Other"] {
            assert_eq!(pieces(&saved, find(&saved, name)).fidelity, FIDELITY_PRECISE, "{name}");
        }
    }

    /// An imported MeshPart, and one a tool creates, come with the value.
    #[test]
    fn a_part_inserted_with_a_fidelity_gets_its_data() {
        let (mut app, _) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let part = InstanceBuilder::new("MeshPart")
            .with_name("New")
            .with_property("MeshId", Variant::ContentId(ContentId::from(MESH)))
            .with_property("CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_DEFAULT)));
        let ws = ed.game.doc.workspace().unwrap();
        ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_child(part));
        let steps = ed.game.doc.undo_len();
        ed.settle_collision_data(true);
        assert_eq!(ed.game.doc.undo_len(), steps);
        let saved = reopened(&ed.game.doc, false);
        assert!(pieces(&saved, find(&saved, "New")).hulls.len() > 1);
    }

    #[test]
    fn a_part_without_its_mesh_keeps_its_fidelity_and_says_so() {
        let (mut app, _) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let r = ed.game.doc.insert(ws, InstanceBuilder::new("MeshPart").with_name("Empty"));
        set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_HULL)));
        assert_eq!(fidelity(&ed.game.doc, r), FIDELITY_BOX);
        assert_eq!(ed.game.doc.prop(r, "CollisionPrecision"), Some(Variant::Float32(0.0)));
        assert!(ed.game.log.iter().any(|line| line.text.contains("Empty: its mesh can't be loaded")));
    }

    /// The server of a live place takes only the data.
    #[test]
    fn team_create_gets_the_new_collision_data() {
        use crate::live_sync::{plan, LiveOp};
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let mut model = rustudio_net::model::LiveModel::new();
        for (id, r) in (0x20..).zip(parts) {
            model.bind_local(id, r);
        }
        let _ = ed.game.doc.marks_for(Reader::TeamCreate);
        for r in parts {
            set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_TUNABLE)));
        }
        let Marks::Some(marks) = ed.game.doc.marks_for(Reader::TeamCreate) else { panic!("the journal overflowed") };
        let plan = plan(&ed.game.doc, &mut model, &marks, &mut || Err("nothing is created".into()));
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        for r in parts {
            let Some(Variant::SharedString(data)) = ed.game.doc.prop(r, "PhysicalConfigData") else { panic!("no data") };
            let sent = plan.ops.iter().any(|op| {
                matches!(op, LiveOp::Property { reference, name, value: rustudio_net::replicator::PropValue::SharedString(sent), .. }
                    if *reference == r && name == "PhysicalConfigData" && sent == data.data())
            });
            assert!(sent, "{:?}", plan.ops);
        }
    }
}
