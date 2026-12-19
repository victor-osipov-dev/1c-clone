use super::*;
use clone1c_rust::core::migration::MigrationPlan;

#[test]
fn apply_summary_of_an_empty_report_says_nothing_changed() {
    assert_eq!(apply_summary(&ApplyReport::default()), "изменений нет");
}

#[test]
fn apply_summary_counts_objects_attributes_and_metadata() {
    let mut report = ApplyReport::default();
    report.migration = MigrationPlan {
        added_objects: vec!["Справочник1".into()],
        removed_objects: vec![("Справочник2".into(), 0)],
        added_attributes: vec![("Справочник1".into(), "Реквизит1".into())],
        removed_attributes: vec![("Справочник2".into(), "Реквизит2".into())],
        dropped_posting_rules: 1,
        ..Default::default()
    };
    report.changed_objects = vec!["Документ1".into()];
    report.changed_attributes = vec![("Документ1".into(), "Сумма".into())];
    report.applied_modules = 2;
    report.applied_forms = 3;
    let summary = apply_summary(&report);
    for part in [
        "добавлено объектов: 1",
        "удалено объектов: 1",
        "изменено объектов: 1",
        "добавлено реквизитов: 1",
        "удалено реквизитов: 1",
        "изменено реквизитов: 1",
        "модулей: 2",
        "форм: 3",
        "правил проведения удалено: 1",
    ] {
        assert!(summary.contains(part), "{:?} missing {:?}", summary, part);
    }
}

#[test]
fn apply_summary_reports_objects_kept_by_a_merge() {
    let mut report = ApplyReport::default();
    report.kept_objects = 4;
    let summary = apply_summary(&report);
    assert!(summary.contains("оставлено объектов: 4"), "{:?}", summary);
}

#[test]
fn apply_mode_defaults_to_merge_only_for_a_smaller_project() {
    assert_eq!(default_apply_mode(2, 5), ApplyMode::Merge);
    assert_eq!(default_apply_mode(5, 5), ApplyMode::Full);
    assert_eq!(default_apply_mode(6, 5), ApplyMode::Full);
}

#[test]
fn model_object_count_covers_objects_and_registers() {
    use clone1c_rust::designer::model::AccKind;
    let mut model = ConfigModel::new("М", "М");
    assert_eq!(model_object_count(&model), 0);
    model.add_catalog("Спр", "Спр").unwrap();
    model.add_document("Док", "Док").unwrap();
    model
        .add_accumulation_register("РегН", "РегН", AccKind::Balances)
        .unwrap();
    model.add_information_register("РегС", "РегС", false).unwrap();
    assert_eq!(model_object_count(&model), 4);
}

#[test]
fn apply_mode_rows_fit_between_the_name_and_the_buttons() {
    let r = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
    for row in [r.merge, r.full] {
        assert!(row.top() >= r.dlg.top(), "{:?}", row);
        assert!(row.bottom() <= r.dlg.bottom(), "{:?}", row);
    }
    assert!(r.merge.bottom() <= r.full.top());
    assert!(r.full.bottom() < r.yes.top());
    // The measured button size is unchanged.
    assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
    assert!(r.merge.left() > r.dlg.left());
    assert!(r.merge.right() < r.dlg.right());
}

#[test]
fn apply_preview_shows_summary_and_the_destructive_warning() {
    let preview = ApplyPreview {
        summary: "Удалено объектов: 1\nУдалено реквизитов: 2".into(),
        destructive: true,
        error: None,
    };
    let lines = apply_preview_lines(&preview, false);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], ("Удалено объектов: 1".to_string(), false));
    assert_eq!(lines[1], ("Удалено реквизитов: 2".to_string(), false));
    assert_eq!(
        lines[2],
        (
            "Есть разрушительные изменения: данные могут быть потеряны".to_string(),
            true
        )
    );
}

#[test]
fn apply_preview_armed_turns_the_warning_into_a_confirmation() {
    let preview = ApplyPreview {
        summary: "Удалено объектов: 1".into(),
        destructive: true,
        error: None,
    };
    let lines = apply_preview_lines(&preview, true);
    assert_eq!(
        lines.last(),
        Some(&("Подтвердите разрушительные изменения".to_string(), true))
    );
}

#[test]
fn apply_preview_error_is_red_and_disables_yes() {
    let preview = ApplyPreview {
        summary: String::new(),
        destructive: false,
        error: Some("неизвестный вид объекта".into()),
    };
    assert_eq!(
        apply_preview_lines(&preview, false),
        vec![("Ошибка: неизвестный вид объекта".to_string(), true)]
    );
    assert_eq!(apply_yes_action(&preview, false), ApplyYes::Ignore);
    assert_eq!(apply_yes_action(&preview, true), ApplyYes::Ignore);
}

#[test]
fn apply_yes_arms_a_destructive_apply_before_it_runs() {
    let safe = ApplyPreview {
        summary: "Добавлено объектов: 1".into(),
        destructive: false,
        error: None,
    };
    assert_eq!(apply_yes_action(&safe, false), ApplyYes::Apply);
    let destructive = ApplyPreview {
        summary: "Удалено объектов: 1".into(),
        destructive: true,
        error: None,
    };
    assert_eq!(apply_yes_action(&destructive, false), ApplyYes::Arm);
    assert_eq!(apply_yes_action(&destructive, true), ApplyYes::Apply);
}

#[test]
fn apply_dialog_grows_for_the_preview_without_moving_buttons_or_rows() {
    let base = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
    let r = apply_confirm_rects_for_lines(egui::pos2(0.0, 0.0), 1000.0, 600.0, 8);
    // Width, mode rows and button size keep the measured geometry.
    assert_eq!(r.dlg.width(), 340.0);
    assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
    assert_eq!(r.merge.top() - r.dlg.top(), base.merge.top() - base.dlg.top());
    assert_eq!(r.full.top() - r.dlg.top(), base.full.top() - base.dlg.top());
    // Buttons sit below the tallest preview block.
    let preview_bottom =
        r.dlg.top() + APPLY_PREVIEW_TOP + 8.0 * APPLY_PREVIEW_LINE_H;
    assert!(preview_bottom + APPLY_PREVIEW_GAP <= r.yes.top());
    assert!(r.yes.bottom() <= r.dlg.bottom());
}

#[test]
fn apply_saves_the_project_only_when_it_has_a_path() {
    let mut project = Project::new(ConfigModel::new("Моя конфигурация", ""));
    assert!(!save_project_after_apply(&project));
    project.path = Some(PathBuf::from("configuration.txt"));
    assert!(save_project_after_apply(&project));
}

#[test]
fn element_tree_icon_maps_known_kinds_and_falls_back() {
    assert_eq!(element_tree_icon("field"), TreeIcon::Attr);
    assert_eq!(element_tree_icon("table"), TreeIcon::Tabs);
    assert_eq!(element_tree_icon("group"), TreeIcon::Forms);
    assert_eq!(element_tree_icon("some-new-kind"), TreeIcon::Common);
}

#[test]
fn form_element_keys_nest_under_their_form() {
    let form = "obj:Номенклатура:form:ФормаЭлемента";
    assert_eq!(
        form_element_tree_key(form, "Код"),
        "obj:Номенклатура:form:ФормаЭлемента:elem:Код"
    );
}

#[test]
fn form_kind_choices_keep_an_unknown_kind_last() {
    assert_eq!(
        form_kind_choices(&DFormKind::List),
        vec![DFormKind::Item, DFormKind::List, DFormKind::Choice]
    );
    let other = form_kind_choices(&DFormKind::Other("wizard".into()));
    assert_eq!(other.len(), 4);
    assert_eq!(other.last(), Some(&DFormKind::Other("wizard".into())));
}

// -- creating and deleting metadata objects ------------------------------

fn next_name(kind: NewObjectKind, model: &ConfigModel) -> String {
    unique_name(kind.base_name(), &kind.taken_names(model))
}

#[test]
fn new_object_default_names_skip_taken_names_per_kind() {
    let mut model = ConfigModel::new("М", "М");
    assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник1");
    model.add_catalog("Справочник1", "").unwrap();
    assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник2");
    // Other kinds keep their own prefix and numbering.
    assert_eq!(next_name(NewObjectKind::Document, &model), "Документ1");
    assert_eq!(
        next_name(NewObjectKind::AccumulationRegister, &model),
        "РегистрНакопления1"
    );
    assert_eq!(
        next_name(NewObjectKind::InformationRegister, &model),
        "РегистрСведений1"
    );
}

#[test]
fn add_object_fills_the_matching_collection_with_defaults() {
    let mut model = ConfigModel::new("М", "М");
    add_object(&mut model, NewObjectKind::Catalog, "Справочник1").unwrap();
    add_object(&mut model, NewObjectKind::Document, "Документ1").unwrap();
    add_object(
        &mut model,
        NewObjectKind::AccumulationRegister,
        "РегистрНакопления1",
    )
    .unwrap();
    add_object(
        &mut model,
        NewObjectKind::InformationRegister,
        "РегистрСведений1",
    )
    .unwrap();
    assert_eq!(model.catalog("Справочник1").unwrap().synonym, "Справочник1");
    assert_eq!(
        model
            .accumulation_register("РегистрНакопления1")
            .unwrap()
            .kind,
        AccKind::Balances
    );
    assert!(!model
        .information_register("РегистрСведений1")
        .unwrap()
        .periodic);
    assert_eq!(model_object_count(&model), 4);
    // A duplicate name is rejected by the model and reported to the GUI.
    assert!(matches!(
        add_object(&mut model, NewObjectKind::Catalog, "Справочник1"),
        Err(ModelError::DuplicateName { .. })
    ));
}

#[test]
fn new_object_is_revealed_and_selected() {
    let (key, expand) = created_object_keys(NewObjectKind::Document, "Документ1");
    assert_eq!(key, "obj:Документ1");
    assert_eq!(
        expand,
        vec![
            "root".to_string(),
            "folder:Документы".to_string(),
            "obj:Документ1".to_string()
        ]
    );
}

#[test]
fn remove_object_drops_it_with_its_children() {
    use clone1c_rust::designer::model::FormDef;
    let mut model = ConfigModel::new("М", "М");
    model.add_catalog("Справочник1", "Справочник1").unwrap();
    let object = ObjectRef::catalog("Справочник1");
    model
        .add_attribute(&object, AttrDef::new("Реквизит1", "", DType::String))
        .unwrap();
    model
        .add_form(&object, FormDef::new("Форма1", "", DFormKind::Item))
        .unwrap();
    model.add_document("Документ1", "Документ1").unwrap();

    remove_object(&mut model, &ObjectKind::Catalog, "Справочник1").unwrap();
    assert!(model.catalog("Справочник1").is_none());
    assert!(model.document("Документ1").is_some());
    // Removing it again reports the missing object.
    assert!(matches!(
        remove_object(&mut model, &ObjectKind::Catalog, "Справочник1"),
        Err(ModelError::NotFound { .. })
    ));
    // Kinds outside the editable model are not removable.
    assert!(remove_object(&mut model, &ObjectKind::Report, "Отчет1").is_err());
}

#[test]
fn selected_object_only_resolves_object_rows() {
    let mut model = ConfigModel::new("М", "М");
    model.add_catalog("Справочник1", "").unwrap();
    model.add_information_register("РегистрСведений1", "", false).unwrap();
    assert_eq!(
        selected_object(&model, "obj:Справочник1"),
        Some((ObjectKind::Catalog, "Справочник1".into()))
    );
    assert_eq!(
        selected_object(&model, "obj:РегистрСведений1"),
        Some((ObjectKind::InformationRegister, "РегистрСведений1".into()))
    );
    // Child rows and branch/root rows are not deletable objects.
    assert_eq!(selected_object(&model, "obj:Справочник1:attr:Реквизит1"), None);
    assert_eq!(selected_object(&model, "folder:Справочники"), None);
    assert_eq!(selected_object(&model, "root"), None);
    assert_eq!(selected_object(&model, "obj:НетТакого"), None);
}

#[test]
fn delete_prompt_names_the_kind_and_object() {
    assert_eq!(
        delete_object_prompt(&ObjectKind::Catalog, "Номенклатура"),
        "Удалить справочник Номенклатура?"
    );
    assert_eq!(
        delete_object_prompt(&ObjectKind::InformationRegister, "Курсы"),
        "Удалить регистр сведений Курсы?"
    );
}

#[test]
fn actions_menu_enables_delete_only_for_a_selected_object() {
    let rows = designer_action_rows(false);
    // Four create commands, a separator, delete and load form extensions.
    assert_eq!(rows.len(), 7);
    assert!(matches!(
        rows.get(5),
        Some(DesignerMenuRow::Action(DesignerAction::Delete, _, false))
    ));
    assert!(matches!(
        rows.get(6),
        Some(DesignerMenuRow::Action(DesignerAction::LoadFormExtensions, _, true))
    ));
    let rows = designer_action_rows(true);
    assert!(matches!(
        rows.get(5),
        Some(DesignerMenuRow::Action(DesignerAction::Delete, _, true))
    ));
    let adds: Vec<NewObjectKind> = rows
        .iter()
        .filter_map(|row| match row {
            DesignerMenuRow::Action(DesignerAction::Add(kind), _, true) => Some(*kind),
            _ => None,
        })
        .collect();
    assert_eq!(adds, NewObjectKind::ALL.to_vec());
}

// -- enterprise interface driven by the configuration --------------------

#[test]
fn enterprise_commands_follow_configuration_and_keep_demo_order() {
    let session = Session::new();
    let commands = enterprise_commands(&session.db.config);
    assert_eq!(
        commands
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Заказы", "Номенклатура", "ОстаткиТоваров"]
    );
    assert_eq!(commands[0].kind, EnterpriseObjectKind::Document);
    assert_eq!(commands[1].kind, EnterpriseObjectKind::Catalog);
    assert_eq!(commands[2].kind, EnterpriseObjectKind::Register);
    assert_eq!(commands[0].title, "Заказы");
}

#[test]
fn object_kinds_map_to_commands_and_list_screens() {
    assert_eq!(
        object_command_kind(&ObjectKind::Catalog),
        Some(EnterpriseObjectKind::Catalog)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::Document),
        Some(EnterpriseObjectKind::Document)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::AccumulationRegister),
        Some(EnterpriseObjectKind::Register)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::InformationRegister),
        Some(EnterpriseObjectKind::Register)
    );
    // Reports are not enterprise commands.
    assert_eq!(object_command_kind(&ObjectKind::Report), None);
    assert_eq!(list_screen(&ObjectKind::Document), ListScreen::Documents);
    assert_eq!(list_screen(&ObjectKind::Catalog), ListScreen::Catalogs);
    assert_eq!(
        list_screen(&ObjectKind::AccumulationRegister),
        ListScreen::Registers
    );
}

#[test]
fn command_links_keep_the_measured_band_geometry() {
    // Demo text widths: Заказы 44px, Номенклатура 86px.
    let xs = layout_command_links(&[44.0, 86.0]);
    assert_eq!(xs, vec![18.0, 86.0]);
    // A third link follows the same 24px gap.
    assert_eq!(layout_command_links(&[44.0, 86.0, 100.0])[2], 196.0);
}

#[test]
fn command_selection_finds_the_clicked_link() {
    let rects = vec![
        (
            egui::Rect::from_min_size(egui::pos2(18.0, 114.0), egui::vec2(44.0, 22.0)),
            EnterpriseCommand {
                name: "Заказы".into(),
                title: "Заказы".into(),
                kind: EnterpriseObjectKind::Document,
            },
        ),
        (
            egui::Rect::from_min_size(egui::pos2(86.0, 114.0), egui::vec2(86.0, 22.0)),
            EnterpriseCommand {
                name: "Номенклатура".into(),
                title: "Номенклатура".into(),
                kind: EnterpriseObjectKind::Catalog,
            },
        ),
    ];
    assert_eq!(
        command_at(&rects, egui::pos2(30.0, 120.0)).map(|c| c.name.as_str()),
        Some("Заказы")
    );
    assert_eq!(
        command_at(&rects, egui::pos2(100.0, 120.0)).map(|c| c.name.as_str()),
        Some("Номенклатура")
    );
    assert_eq!(command_at(&rects, egui::pos2(10.0, 120.0)), None);
    assert_eq!(command_at(&rects, egui::pos2(300.0, 120.0)), None);
}

#[test]
fn list_columns_come_from_the_form_model_table() {
    let session = Session::new();
    let form = clone1c_rust::forms::ListForm::open(&session.db, "Заказы").unwrap();
    assert_eq!(
        list_columns(&form.model),
        vec!["Дата", "Номер", "Проведен", "Комментарий"]
    );
}

#[test]
fn enterprise_write_persists_snapshot_and_initialize_restores_it() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = std::env::temp_dir().join(format!(
        "remove1c-snap-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let fake_base = dir.join("FakeBase.dt");
    // Simulate the enterprise write handler: seeded demo + new document written.
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    app.session.apply_op("enterprise.openSection", "", "Заказы");
    app.create_doc_gui();
    assert!(app.session.item.is_some(), "document item form opens");
    app.session.item_add_row("Товары").unwrap();
    app.session
        .item_set_cell("Товары", 0, "Номенклатура", Value::String("Демо-товар".into()))
        .unwrap();
    app.session
        .item_set_cell("Товары", 0, "Цена", Value::Number(5.0))
        .unwrap();
    app.session.write_item().unwrap();
    let before = app
        .session
        .db
        .documents
        .get("Заказы")
        .map(|d| d.len())
        .unwrap_or(0);
    assert!(before >= 3, "two seeded docs + the written one, got {}", before);

    // Persist through the same helper the GUI write handlers call.
    let work = clone1c_rust::startup::work_dir_for(&fake_base);
    std::fs::create_dir_all(&work).unwrap();
    let snap = work.join("data.snapshot");
    let _ = std::fs::remove_file(&snap);
    app.data_snapshot_path = Some(snap.clone());
    app.persist_data_snapshot();
    assert!(snap.exists(), "data.snapshot must appear after write_item");
    let text = std::fs::read_to_string(&snap).unwrap();
    assert!(text.starts_with("remove1c-data-snapshot 1"));

    // A fresh App initialized for the same base path restores the snapshot
    // (the work dir is derived from source_path inside initialize).
    let mut restored = App::blank();
    restored.source_path = Some(fake_base.to_string_lossy().into_owned());
    restored.initialize(Session::new(), false, None);
    assert_eq!(
        restored.data_snapshot_path.as_deref(),
        Some(snap.as_path()),
        "enterprise initialize must attach the work-dir snapshot"
    );
    let after = restored
        .session
        .db
        .documents
        .get("Заказы")
        .map(|d| d.len())
        .unwrap_or(0);
    assert_eq!(after, before, "snapshot overlay restores written documents");
    assert!(
        restored
            .session
            .db
            .document("Заказы", "00000003")
            .is_some(),
        "the newly written document number survives the round-trip"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

fn demo_app_with_list(object: &str) -> App {
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", object);
    assert!(ok, "openSection {} failed: {}", object, detail);
    app.doc_sel = 0;
    app.cat_sel = 0;
    app
}

#[test]
fn doclist_menu_actions_mark_unpost_refresh_copy_and_open() {
    let mut app = demo_app_with_list("Заказы");
    // mark / unmark the selected document
    app.activate_menu_item(MAct::ToggleMark, 1.0);
    assert!(app.session.db.document("Заказы", "00000001").unwrap().marked);
    app.activate_menu_item(MAct::ToggleMark, 2.0);
    assert!(!app.session.db.document("Заказы", "00000001").unwrap().marked);
    // post + unpost the selected document
    app.activate_menu_item(MAct::Post, 3.0);
    assert!(app.session.db.document("Заказы", "00000001").unwrap().posted);
    app.activate_menu_item(MAct::Unpost, 4.0);
    assert!(!app.session.db.document("Заказы", "00000001").unwrap().posted);
    // edit opens the item form
    app.activate_menu_item(MAct::EditDoc, 5.0);
    assert!(app.session.item.is_some());
    assert_eq!(app.session.item.as_ref().unwrap().number, "00000001");
    // show in list closes the item and refreshes the list
    app.activate_menu_item(MAct::ShowInList, 6.0);
    assert!(app.session.item.is_none());
    assert_eq!(app.doc_rows().len(), 2);
    // copy creates a new unnumbered document with the same lines
    app.doc_sel = 0;
    app.activate_menu_item(MAct::CopyDoc, 7.0);
    let copy = app.session.item.as_ref().expect("copy item form");
    assert!(copy.is_new);
    assert_eq!(copy.table_rows("Товары").len(), 1);
    app.activate_menu_item(MAct::ShowInList, 8.0);
    // refresh keeps the list usable
    app.activate_menu_item(MAct::RefreshList, 9.0);
    assert_eq!(app.doc_rows().len(), 2);
    // find focuses the search field
    app.activate_menu_item(MAct::Find, 10.0);
    assert!(app.doc_search_focus);
}

#[test]
fn tabular_menu_actions_add_copy_delete_and_move_rows() {
    let mut app = demo_app_with_list("Заказы");
    app.activate_menu_item(MAct::EditDoc, 1.0);
    let form = app.session.item.as_ref().unwrap();
    assert_eq!(form.table_rows("Товары").len(), 1);
    app.line_sel = 0;
    app.activate_menu_item(MAct::CopyRow, 2.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        2
    );
    assert_eq!(app.line_sel, 1);
    let second_nom = app.session.item.as_ref().unwrap().table_rows("Товары")[1]
        .get("Номенклатура")
        .cloned();
    assert!(matches!(second_nom, Some(Value::String(_))));
    // move the copied row up
    app.activate_menu_item(MAct::MoveRowUp, 3.0);
    assert_eq!(app.line_sel, 0);
    // delete it
    app.activate_menu_item(MAct::DeleteRow, 4.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        1
    );
    app.activate_menu_item(MAct::Add, 5.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        2
    );
}

#[test]
fn catalog_menu_actions_mark_copy_edit_and_delete() {
    let mut app = demo_app_with_list("Номенклатура");
    let initial = app.session.list.as_ref().unwrap().rows.len();
    assert!(initial >= 2);
    app.cat_sel = 0;
    let code = app.session.list.as_ref().unwrap().rows[0].key.clone();
    // mark toggles the item flag
    app.activate_menu_item(MAct::ToggleMark, 1.0);
    assert!(app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
    let marked = app.session.list.as_ref().unwrap().rows[0].marked;
    assert!(marked, "reloaded list shows the marked flag");
    app.activate_menu_item(MAct::ToggleMark, 2.0);
    assert!(!app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
    // edit opens the catalog item
    app.cat_sel = 0;
    app.activate_menu_item(MAct::EditDoc, 3.0);
    assert!(app.session.item.is_some());
    assert_eq!(app.session.item.as_ref().unwrap().number, code);
    // copy opens a new catalog item with "(копия)" in the name
    app.activate_menu_item(MAct::CopyDoc, 4.0);
    let copy = app.session.item.as_ref().unwrap();
    assert!(copy.is_new);
    let copied_name = copy
        .fields
        .get("Наименование")
        .map(|v| v.to_1c_string())
        .unwrap_or_default();
    assert!(copied_name.ends_with("(копия)"), "got {}", copied_name);
    app.activate_menu_item(MAct::ShowInList, 5.0);
    // delete removes the selected item from the database
    app.cat_sel = 0;
    let code2 = app.session.list.as_ref().unwrap().rows[0].key.clone();
    app.activate_menu_item(MAct::DeleteDoc, 6.0);
    assert!(app.session.db.catalog_item("Номенклатура", &code2).is_none());
    assert_eq!(app.session.list.as_ref().unwrap().rows.len(), initial - 1);
    // search filters the catalog list through reload_current_list
    app.doc_search = "ДТест".to_string();
    app.reload_current_list();
    let filtered = app.session.list.as_ref().unwrap().filtered_rows();
    assert_eq!(filtered.len(), 1);
    assert!(app.session
        .list
        .as_ref()
        .unwrap()
        .rows[filtered[0]]
        .description
        .contains("ДТест"));
}

fn designer_app_with_demo() -> App {
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    app.mode_designer = true;
    app.ensure_project();
    app.designer_expanded.insert("root".into());
    app.designer_expanded
        .insert(format!("folder:{}", object_kind_branch(&ObjectKind::Catalog)));
    app
}

#[test]
fn object_editor_opens_by_object_key_and_jumps_to_child_tab() {
    let mut app = designer_app_with_demo();
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    assert!(app.editor_open);
    assert_eq!(app.editor_object, "Номенклатура");
    assert_eq!(app.editor_page, 0);
    let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Номенклатура");
    let titles: Vec<&str> = tabs.iter().map(|t| t.title).collect();
    assert_eq!(titles.first().copied(), Some("Основные"));
    assert!(titles.contains(&"Данные"));
    assert!(titles.contains(&"Формы"));
    assert_eq!(titles.len(), 15, "catalog has the 15 real 1C tabs");
    // A tree child row opens the same editor on the owning tab.
    assert!(app.open_editor_for_key("obj:Номенклатура:attr:Цена"));
    let data_page = tabs.iter().position(|t| t.id == ObjTabId::Data).unwrap();
    assert_eq!(app.editor_page, data_page);
    assert!(app.open_editor_for_key("obj:Номенклатура:form:ФормаЭлемента"));
    let forms_page = tabs.iter().position(|t| t.id == ObjTabId::Forms).unwrap();
    assert_eq!(app.editor_page, forms_page);
    // Non-object rows are not opened by the editor.
    assert!(!app.open_editor_for_key("root"));
    assert!(!app.open_editor_for_key("folder:Справочники"));
}

#[test]
fn object_editor_main_field_edit_commits_to_project_and_config() {
    let mut app = designer_app_with_demo();
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    let fields = obj_editor::main_fields(app.project.as_ref().unwrap(), "Номенклатура");
    assert_eq!(fields.len(), 8);
    assert_eq!(fields[0].label, "Имя");
    let syn = fields.iter().find(|f| f.key == "synonym").unwrap();
    assert!(syn.editable);
    app.start_editor_focus(EditorFocus::Main("synonym".into()), syn.value.clone());
    app.editor_edit = "Товары и услуги".into();
    assert!(app.commit_editor_focus(1.0));
    assert!(app.editor_focus.is_none());
    let model_syn = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .synonym
        .clone();
    assert_eq!(model_syn, "Товары и услуги");
    assert!(app.project.as_ref().unwrap().dirty);
    assert_eq!(
        app.session.db.config.object("Номенклатура").unwrap().synonym,
        "Товары и услуги"
    );
    // Committing an unchanged buffer is a no-op and leaves no focus.
    app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
    assert!(app.commit_editor_focus(2.0));
    assert!(app.editor_focus.is_none());
    // Esc-like cancel: dropping the focus restores nothing to the model.
    app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
    app.editor_edit = "Черновик".into();
    app.editor_focus = None;
    app.editor_edit.clear();
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .synonym,
        "Товары и услуги"
    );
}

#[test]
fn object_editor_renames_object_and_updates_selection() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", None));
    app.start_editor_focus(EditorFocus::Main("name".into()), "Номенклатура".into());
    app.editor_edit = "НоменклатураНовая".into();
    assert!(app.commit_editor_focus(1.0));
    assert_eq!(app.editor_object, "НоменклатураНовая");
    assert_eq!(app.designer_sel, "obj:НоменклатураНовая");
    let model = &app.project.as_ref().unwrap().model;
    assert!(model.catalog("Номенклатура").is_none());
    assert!(model.catalog("НоменклатураНовая").is_some());
    assert!(app.session.db.config.object("НоменклатураНовая").is_some());
}

#[test]
fn object_editor_data_and_forms_tabs_add_and_remove_rows() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Data)));
    let attrs_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .attributes
        .len();
    app.run_editor_add(EditorAddAction::Attribute, 1.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.attributes.len(), attrs_before + 1);
    let new_attr = cat.attributes.last().unwrap().name.clone();
    assert!(new_attr.starts_with("Реквизит"));
    app.run_editor_remove(EditorRemoveAction::Attribute(new_attr), 2.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .attributes
            .len(),
        attrs_before
    );
    let sections_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .tabular_sections
        .len();
    app.run_editor_add(EditorAddAction::TabularSection, 3.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.tabular_sections.len(), sections_before + 1);
    let ts = cat.tabular_sections.last().unwrap().name.clone();
    assert!(ts.starts_with("ТабличнаяЧасть"));
    app.run_editor_add(EditorAddAction::TabularAttribute(ts.clone()), 4.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    let section = cat.tabular_sections.iter().find(|s| s.name == ts).unwrap();
    assert_eq!(section.attributes.len(), 1);
    let ts_attr = section.attributes[0].name.clone();
    app.run_editor_remove(EditorRemoveAction::TabularAttribute(ts.clone(), ts_attr), 5.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert!(cat.tabular_sections.iter().find(|s| s.name == ts).unwrap().attributes.is_empty());
    app.run_editor_remove(EditorRemoveAction::TabularSection(ts), 6.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .tabular_sections
            .len(),
        sections_before
    );
    // Forms tab
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Forms)));
    let forms_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .forms
        .len();
    app.run_editor_add(EditorAddAction::Form, 7.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.forms.len(), forms_before + 1);
    let form = cat.forms.last().unwrap().name.clone();
    app.run_editor_remove(EditorRemoveAction::Form(form), 8.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .len(),
        forms_before
    );
}

#[test]
fn object_editor_tabs_expose_real_model_data_and_table_actions() {
    let app = designer_app_with_demo();
    let project = app.project.as_ref().unwrap();
    let data = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Data);
    assert!(!data.sections.is_empty(), "Данные tab must show real attributes");
    let attrs = data.sections.iter().find(|s| s.title == "Реквизиты").expect("Реквизиты section");
    assert!(attrs
        .rows
        .iter()
        .any(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)));
    assert!(data.actions.contains(&ObjAction::AddAttribute));
    assert!(data.actions.contains(&ObjAction::RemoveAttribute));
    let row = attrs.rows.iter().find(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)).unwrap();
    assert!(matches!(
        editor_row_remove_action(ObjTabId::Data, "Реквизиты", row),
        Some(EditorRemoveAction::Attribute(ref n)) if n == "Цена"
    ));
    let forms = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Forms);
    assert!(!forms.sections.is_empty());
    assert!(forms.actions.contains(&ObjAction::AddForm));
    // Numbering tab is a real field page (Длина кода) and editable.
    let numbering = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Numbering);
    assert!(numbering
        .sections
        .iter()
        .flat_map(|s| s.fields.iter())
        .any(|f| f.id == "code_length" && f.editable));
}

#[test]
fn object_editor_numbering_field_commits_and_keeps_focus_on_error() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Numbering)));
    let before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .code_length;
    app.start_editor_focus(
        EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
        before.to_string(),
    );
    assert_eq!(
        ed_selection(app.editor_caret, app.editor_sel_anchor),
        Some((0, before.to_string().chars().count())),
        "fresh focus selects the whole value for replacement"
    );
    app.editor_edit = "7".into();
    assert!(app.commit_editor_focus(1.0));
    assert_eq!(
        app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
        7
    );
    assert!(app.editor_sel_anchor.is_none());
    // An invalid number is rejected, the field keeps its buffer and the
    // model stays untouched (no silent save).
    app.start_editor_focus(
        EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
        "7".into(),
    );
    app.editor_edit = "abc".into();
    assert!(!app.commit_editor_focus(2.0));
    assert!(app.editor_focus.is_some());
    assert_eq!(app.editor_edit, "abc");
    assert_eq!(
        app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
        7
    );
}

#[test]
fn editor_text_ops_insert_at_caret_replace_selection_and_backspace() {
    let mut chars: Vec<char> = "Номенклатура".chars().collect();
    let mut caret = 4; // after "Номе"
    let mut anchor = None;
    ed_insert(&mut chars, &mut caret, &mut anchor, "X");
    assert_eq!(chars.iter().collect::<String>(), "НомеXнклатура");
    assert_eq!(caret, 5);
    // Select the whole value (like Ctrl+A) and type: replaces, not appends.
    anchor = Some(0);
    caret = chars.len();
    ed_insert(&mut chars, &mut caret, &mut anchor, "Товары");
    assert_eq!(chars.iter().collect::<String>(), "Товары");
    assert_eq!(caret, 6);
    assert!(anchor.is_none());
    // Selection deletion.
    anchor = Some(0);
    caret = 3;
    assert!(ed_delete_selection(&mut chars, &mut caret, &mut anchor));
    assert_eq!(chars.iter().collect::<String>(), "ары");
    assert_eq!(caret, 0);
    // Backspace in the middle deletes before the caret, not at the end.
    let mut chars: Vec<char> = "Товары".chars().collect();
    let mut caret = 3;
    let mut anchor = None;
    assert!(!ed_delete_selection(&mut chars, &mut caret, &mut anchor));
    caret -= 1;
    chars.remove(caret);
    assert_eq!(chars.iter().collect::<String>(), "Тоары");
    assert_eq!(caret, 2);
}

#[test]
fn object_editor_opens_and_applies_object_module() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", None));
    app.open_module_editor_for("Номенклатура");
    assert!(app.module_window_open);
    assert_eq!(app.module_object, "Номенклатура");
    app.module_buf = "Процедура ПередЗаписью(Отказ)\nКонецПроцедуры\n".to_string();
    app.apply_module(1.0);
    assert!(app.module_error.is_none());
    let saved = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .module
        .clone();
    assert_eq!(saved, app.module_buf);
    assert!(app.project.as_ref().unwrap().dirty);
    // Reopening loads the saved module text.
    app.module_window_open = false;
    app.open_module_editor_for("Номенклатура");
    assert!(app.module_buf.contains("ПередЗаписью"));
    // Unchanged module is a no-op.
    app.apply_module(2.0);
    assert!(app.module_error.is_none());

    // Preserved metadata object module read/write.
    let meta = clone1c_rust::meta::MetadataObject {
        name: "ПеречислениеДляТеста".into(),
        synonym: "ПеречислениеДляТеста".into(),
        kind: ObjectKind::Enumeration,
        attributes: vec![],
        tabular_sections: vec![],
        forms: vec![],
        module: "СтарыйМодуль".into(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    };
    let preserved = clone1c_rust::designer::model::PreservedObject::from_metadata(&meta)
        .expect("snapshot");
    let mut project = app.project.take().unwrap();
    project.model.preserved_objects.push(preserved);
    assert_eq!(
        object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
        Some("СтарыйМодуль")
    );
    set_object_module_source(&mut project, "ПеречислениеДляТеста", "НовыйМодуль").unwrap();
    assert_eq!(
        object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
        Some("НовыйМодуль")
    );
    assert!(project.dirty);
    // Unsupported object kind returns an error instead of dropping text.
    assert!(set_object_module_source(&mut project, "НетТакогоОбъекта", "X").is_err());
}

#[test]
fn text_ellipsis_fits_measured_width() {
    let ctx = egui::Context::default();
    let mut out: Option<(String, String, f32, f32)> = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 200.0),
        )),
        ..Default::default()
    };
    let mut frame_out = ctx.run_ui(input, |ui| {
        let p = ui.painter();
        let full = fit_text_ellipsis(p, "Коротко", 400.0);
        let cut = fit_text_ellipsis(p, "ОченьДлинноеИмяРеквизитаКотороеНеПомещается", 80.0);
        let font = egui::FontId::proportional(13.0);
        let w_cut = p
            .layout_no_wrap(cut.clone(), font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        let w_full = p
            .layout_no_wrap(
                "ОченьДлинноеИмяРеквизитаКотороеНеПомещается".to_string(),
                font,
                egui::Color32::BLACK,
            )
            .size()
            .x;
        out = Some((full, cut, w_cut, w_full));
    });
    frame_out.textures_delta.clear();
    let (full, cut, w_cut, w_full) = out.expect("one frame was laid out");
    assert_eq!(full, "Коротко");
    assert!(cut.ends_with('…'));
    assert!(w_cut <= 80.0, "cut width {} > 80", w_cut);
    assert!(w_full > 80.0);
}

#[test]
fn designer_tree_rows_are_cached_between_frames_and_invalidated_by_model() {
    let mut app = designer_app_with_demo();
    app.designer_expanded.insert("obj:Номенклатура".into());
    let a = app.designer_rows_cached();
    let b = app.designer_rows_cached();
    assert!(std::rc::Rc::ptr_eq(&a, &b), "unchanged state reuses the cached rows");
    assert!(a.iter().any(|r| r.key == "obj:Номенклатура"));
    // Adding an attribute changes the model signature and rebuilds rows.
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    app.run_editor_add(EditorAddAction::Attribute, 1.0);
    let c = app.designer_rows_cached();
    assert!(!std::rc::Rc::ptr_eq(&a, &c));
}


#[test]
fn support_hints_and_dialog_geometry_are_stable() {
    assert_eq!(support_state_hint(0), "Объект поставщика не редактируется");
    assert_eq!(
        support_state_hint(1),
        "Объект поставщика редактируется с сохранением поддержки"
    );
    assert_eq!(support_state_hint(2), "Объект поставщика снят с поддержки");
    let dlg = support_dialog_rect(0.0, 0.0, 1000.0, 700.0);
    let (ok, cancel, help) = support_button_rects(dlg);
    assert!(dlg.contains(ok.center()));
    assert!(dlg.contains(cancel.center()));
    assert!(dlg.contains(help.center()));
    assert!(ok.right() < cancel.left());
    let row = support_radio_rect(dlg, 1, 1);
    assert!(dlg.contains(row.center()));
    assert!(row.top() > support_radio_rect(dlg, 0, 2).bottom());
    assert!(support_close_rect(dlg).right() <= dlg.right());
}

#[test]
fn common_branch_lists_real_subsystems_and_object_checklist() {
    use clone1c_rust::meta::{MetadataRef, Subsystem};
    let mut app = designer_app_with_demo();
    let mut cfg = app.session.db.config.clone();
    cfg.subsystem_defs = vec![
        Subsystem {
            guid: "11111111-1111-1111-1111-111111111111".into(),
            name: "Банк".into(),
            synonym: "Банк".into(),
            parent: None,
            children: vec!["Касса".into()],
            content: vec![MetadataRef {
                guid: "22222222-2222-2222-2222-222222222222".into(),
                kind_code: 19,
                name: "ОтчетПоБанку".into(),
                synonym: "Отчет по банку".into(),
            }],
            in_panel: false,
            panel_order: usize::MAX,
        },
        Subsystem {
            guid: "33333333-3333-3333-3333-333333333333".into(),
            name: "Касса".into(),
            synonym: "Касса".into(),
            parent: Some("Банк".into()),
            children: vec![],
            content: vec![],
            in_panel: false,
            panel_order: usize::MAX,
        },
    ];
    app.session.db.config = cfg;
    app.designer_expanded.insert("root".into());
    app.designer_expanded.insert("common".into());
    app.designer_expanded.insert("common:subsystems".into());
    app.designer_expanded
        .insert("subsys:11111111-1111-1111-1111-111111111111".into());
    let rows = app.designer_rows_cached();
    assert!(rows.iter().any(|r| r.key == "common" && r.label == "Общие"));
    assert!(rows.iter().any(|r| r.label == "Подсистемы"));
    assert!(rows.iter().any(|r| r.label == "Общие модули"));
    assert!(rows.iter().any(|r| r.label == "Языки"));
    assert!(rows
        .iter()
        .any(|r| r.key == "subsys:11111111-1111-1111-1111-111111111111" && r.level == 3));
    assert!(rows
        .iter()
        .any(|r| r.key == "subsys:33333333-3333-3333-3333-333333333333" && r.level == 4));

    let checks = collect_sub_check_rows(&app.session.db.config, "ОтчетПоБанку", &HashSet::new());
    assert_eq!(checks.len(), 1);
    assert!(checks[0].checked && checks[0].has_children && !checks[0].expanded);
    let expanded: HashSet<String> =
        HashSet::from(["11111111-1111-1111-1111-111111111111".to_string()]);
    let checks = collect_sub_check_rows(&app.session.db.config, "ОтчетПоБанку", &expanded);
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[1].label, "Касса");
    assert_eq!(checks[1].level, 1);
    assert!(!checks[1].checked);
}
