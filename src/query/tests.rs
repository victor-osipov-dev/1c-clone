use super::{execute, QueryError};
use crate::core::{Db, DbError, InformationRecord, PostingRule, Ref, TabularRow, Value};
use crate::lang::run_module_with_db;
use crate::meta::demo::{demo_configuration, demo_information_register};
use std::collections::BTreeMap;

fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn demo_db() -> Db {
    let mut db = Db::new(demo_configuration());
    db.add_posting_rule(PostingRule {
        document: "Заказы".into(),
        tabular_section: "Товары".into(),
        register: "ОстаткиТоваров".into(),
        dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
        resource_map: vec![("Количество".into(), "Количество".into())],
    });
    let nom1 = db
        .create_catalog_item("Номенклатура", "", "Демо-товар")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Цена".into(), Value::Number(100.0));
    }
    let nom2 = db
        .create_catalog_item("Номенклатура", "", "ДТест-товар")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Цена".into(), Value::Number(250.0));
    }

    let mut doc1 = db.new_document("Заказы").unwrap();
    doc1.date = "31.12.2026 23:00:00".into();
    doc1.attrs
        .insert("Комментарий".into(), Value::String("Первый".into()));
    let mut row = TabularRow::new();
    row.insert("Номенклатура".into(), Value::Ref(nom1.clone()));
    row.insert("Цена".into(), Value::Number(100.0));
    row.insert("Количество".into(), Value::Number(2.0));
    row.insert("Скидка".into(), Value::Number(10.0));
    row.insert("Сумма".into(), Value::Number(180.0));
    doc1.tabular_rows_mut("Товары").push(row);
    let num1 = db.save_document("Заказы", doc1).unwrap();
    db.post_document("Заказы", &num1).unwrap();

    let mut doc2 = db.new_document("Заказы").unwrap();
    doc2.date = "02.01.2027 10:00:00".into();
    doc2.attrs
        .insert("Комментарий".into(), Value::String("Второй".into()));
    let mut r1 = TabularRow::new();
    r1.insert("Номенклатура".into(), Value::Ref(nom1));
    r1.insert("Цена".into(), Value::Number(100.0));
    r1.insert("Количество".into(), Value::Number(2.0));
    r1.insert("Скидка".into(), Value::Number(10.0));
    r1.insert("Сумма".into(), Value::Number(180.0));
    let mut r2 = TabularRow::new();
    r2.insert("Номенклатура".into(), Value::Ref(nom2));
    r2.insert("Цена".into(), Value::Number(250.0));
    r2.insert("Количество".into(), Value::Number(4.0));
    r2.insert("Скидка".into(), Value::Number(0.0));
    r2.insert("Сумма".into(), Value::Number(1000.0));
    doc2.tabular_rows_mut("Товары").push(r1);
    doc2.tabular_rows_mut("Товары").push(r2);
    let _ = db.save_document("Заказы", doc2).unwrap();
    db
}

#[test]
fn catalog_select_with_where_and_star() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Код, Наименование, Цена, Ссылка ИЗ Номенклатура ГДЕ Цена >= 200 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Наименование", "Цена", "Ссылка"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("000000002".into()));
    assert_eq!(res.rows[0][1], Value::String("ДТест-товар".into()));
    assert_eq!(res.rows[0][2], Value::Number(250.0));
    assert_eq!(
        res.rows[0][3],
        Value::Ref(Ref::new("Номенклатура", "000000002"))
    );
    assert_eq!(res.column_index("цена"), Some(2));

    let star = execute(
        &db,
        "ВЫБРАТЬ * ИЗ Номенклатура ГДЕ Наименование = \"Демо-товар\"",
        &params(&[]),
    )
    .unwrap();
    for name in ["Код", "Наименование", "ПометкаУдаления", "Цена", "Ссылка"] {
        assert!(star.column_index(name).is_some(), "missing {}", name);
    }
    let price_idx = star.column_index("Цена").unwrap();
    assert_eq!(star.rows[0][price_idx], Value::Number(100.0));
    assert_eq!(star.rows.len(), 1);
}

#[test]
fn union_all_distinct_order_and_parameters() {
    let db = demo_db();
    let all = execute(
        &db,
        "ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         ОБЪЕДИНИТЬ ВСЕ \
         ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.columns, vec!["Имя"]);
    assert_eq!(all.rows.len(), 4);

    let distinct = execute(
        &db,
        "ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         ОБЪЕДИНИТЬ \
         ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         УПОРЯДОЧИТЬ ПО Имя УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(distinct.columns, vec!["Имя"]);
    assert_eq!(distinct.rows.len(), 2);
    assert_eq!(distinct.rows[0][0], Value::String("Демо-товар".into()));
    assert_eq!(distinct.rows[1][0], Value::String("ДТест-товар".into()));

    let with_params = execute(
        &db,
        "ВЫБРАТЬ Цена ИЗ Номенклатура ГДЕ Цена >= &Мин \
         ОБЪЕДИНИТЬ ВСЕ \
         ВЫБРАТЬ Цена ИЗ Номенклатура ГДЕ Цена < &Мин \
         УПОРЯДОЧИТЬ ПО 1",
        &params(&[("Мин", Value::Number(200.0))]),
    )
    .unwrap();
    assert_eq!(
        with_params.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)],
        ]
    );

    // Parenthesized branches and a mismatched column count.
    let nested = execute(
        &db,
        "(ВЫБРАТЬ Код ИЗ Номенклатура) ОБЪЕДИНИТЬ (ВЫБРАТЬ Код ИЗ Номенклатура)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nested.rows.len(), 2);
    let err = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ОБЪЕДИНИТЬ ВЫБРАТЬ Код, Наименование ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap_err();
    assert!(matches!(err, QueryError::Syntax(_)));
}

#[test]
fn document_order_desc_top_and_date_chronology() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 Д.Номер, Д.Дата, Д.Проведен ИЗ Заказы КАК Д УПОРЯДОЧИТЬ ПО Д.Дата УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Дата", "Проведен"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("00000002".into()),
            Value::Date("02.01.2027 10:00:00".into()),
            Value::Bool(false)
        ]]
    );

    // Chronological (not DD.MM.YYYY lexicographic) ascending order.
    let all = execute(
        &db,
        "ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Дата ВОЗР",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
    assert_eq!(all.rows[0][0], Value::String("00000001".into()));
    assert_eq!(all.rows[1][0], Value::String("00000002".into()));
}

#[test]
fn distinct_and_top_order_of_operations() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ РАЗЛИЧНЫЕ Т.Цена ИЗ Заказы.Товары КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)]
        ]
    );

    // Pipeline: WHERE -> projection -> DISTINCT -> ORDER BY -> TOP.
    let res = execute(
        &db,
        "ВЫБРАТЬ РАЗЛИЧНЫЕ ПЕРВЫЕ 1 Т.Цена ИЗ Заказы.Товары КАК Т УПОРЯДОЧИТЬ ПО Т.Цена УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.rows, vec![vec![Value::Number(250.0)]]);
}

#[test]
fn aliases_quoted_aliases_and_table_qualification() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Д.Номер КАК \"НомерДок\", Д.Комментарий КАК Комм ИЗ Заказы КАК Д УПОРЯДОЧИТЬ ПО НомерДок",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["НомерДок", "Комм"]);
    assert_eq!(res.rows.len(), 2);
    assert_eq!(res.rows[0][0], Value::String("00000001".into()));
    assert_eq!(res.rows[0][1], Value::String("Первый".into()));
    assert_eq!(res.rows[1][0], Value::String("00000002".into()));
    assert_eq!(res.rows[1][1], Value::String("Второй".into()));

    let by_table = execute(
        &db,
        "ВЫБРАТЬ Заказы.Номер, Заказы.Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО 2 УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(by_table.rows[0][0], Value::String("00000002".into()));
    assert_eq!(by_table.rows[1][0], Value::String("00000001".into()));
}

#[test]
fn parameters_and_arithmetic_precedence() {
    let db = demo_db();
    let p = params(&[
        ("МинЦена", Value::Number(200.0)),
        ("Надбавка", Value::Number(10.0)),
    ]);
    let res = execute(
        &db,
        "ВЫБРАТЬ Наименование, Цена + &Надбавка КАК Итог ИЗ Номенклатура ГДЕ Цена >= &МинЦена",
        &p,
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Наименование", "Итог"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("ДТест-товар".into()),
            Value::Number(260.0)
        ]]
    );

    let calc = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 2 + 3 * 4 КАК Результат, (2 + 3) * 4 КАК Другой, -2 + 10 / 2 КАК Третий ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        calc.rows,
        vec![vec![
            Value::Number(14.0),
            Value::Number(20.0),
            Value::Number(3.0)
        ]]
    );
}

#[test]
fn tabular_source_computed_columns_and_parent_fields() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Заказы.Номер КАК НомерЗаказа, Т.Номенклатура, Т.Цена * Т.Количество КАК Сумма2 ИЗ Заказы.Товары КАК Т ГДЕ Т.Цена * Т.Количество > 500 УПОРЯДОЧИТЬ ПО Сумма2 УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["НомерЗаказа", "Номенклатура", "Сумма2"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("00000002".into()));
    assert_eq!(
        res.rows[0][1],
        Value::Ref(Ref::new("Номенклатура", "000000002"))
    );
    assert_eq!(res.rows[0][2], Value::Number(1000.0));

    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000002")),
    )]);
    let parent_alias = execute(
        &db,
        "ВЫБРАТЬ Т.Номер, Цена, Количество ИЗ Заказы.Товары КАК Т ГДЕ Т.Номенклатура = &Ном",
        &p,
    )
    .unwrap();
    assert_eq!(parent_alias.rows.len(), 1);
    assert_eq!(parent_alias.rows[0][0], Value::String("00000002".into()));
    assert_eq!(parent_alias.rows[0][1], Value::Number(250.0));
    assert_eq!(parent_alias.rows[0][2], Value::Number(4.0));

    let full_path = execute(
        &db,
        "ВЫБРАТЬ Заказы.Товары.Номенклатура ИЗ Заказы.Товары ГДЕ Заказы.Номер = \"00000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(full_path.rows.len(), 1);
    assert_eq!(
        full_path.rows[0][0],
        Value::Ref(Ref::new("Номенклатура", "000000001"))
    );
}

#[test]
fn register_movements_select() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Регистратор", "Номенклатура", "Количество"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(
        res.rows[0][0],
        Value::Ref(Ref::new("Заказы", "00000001"))
    );
    assert_eq!(
        res.rows[0][1],
        Value::Ref(Ref::new("Номенклатура", "000000001"))
    );
    assert_eq!(res.rows[0][2], Value::Number(2.0));
}

#[test]
fn query_errors_syntax_table_field_join() {
    let db = demo_db();
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ ИЗ Заказы", &params(&[])),
        Err(QueryError::Syntax(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ НетТакойТаблицы", &params(&[])),
        Err(QueryError::UnknownTable(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ Заказы.НетТакойТЧ", &params(&[])),
        Err(QueryError::UnknownTable(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ НетПоля ИЗ Заказы", &params(&[])),
        Err(QueryError::UnknownField(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ НетПоля = 1", &params(&[])),
        Err(QueryError::UnknownField(_))
    ));
    // Comma sources are a cross join now, not an error.
    let cross = execute(&db, "ВЫБРАТЬ * ИЗ Заказы, Номенклатура", &params(&[])).unwrap();
    assert_eq!(cross.rows.len(), 4);
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ Заказы КАК Д ЛЕВОЕ СОЕДИНЕНИЕ Номенклатура КАК Н", &params(&[])),
        Err(QueryError::Syntax(_))
    ));
}

#[test]
fn english_keywords_and_distinct() {
    let db = demo_db();
    let res = execute(
        &db,
        "select top 1 d.Номер as Num, d.Дата as Dt from Заказы as d where not d.Проведен and d.Номер <> \"000\" order by Dt desc",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Num", "Dt"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("00000002".into()));
    assert_eq!(
        res.rows[0][1],
        Value::Date("02.01.2027 10:00:00".into())
    );

    let distinct = execute(
        &db,
        "SELECT DISTINCT T.Цена FROM Заказы.Товары AS T ORDER BY T.Цена ASC",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        distinct.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)]
        ]
    );
}

#[test]
fn date_literal_comparison_and_selection() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата >= '20270101' УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.rows, vec![vec![Value::String("00000002".into())]]);

    let exact = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата = '20261231230000'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(exact.rows, vec![vec![Value::String("00000001".into())]]);

    let literal = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 '20261231230000' КАК Д ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        literal.rows[0][0],
        Value::Date("31.12.2026 23:00:00".into())
    );
}

#[test]
fn null_equality_and_undefined_sorts_last() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Undefined);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }

    for direction in ["ВОЗР", "УБЫВ"] {
        let res = execute(
            &db,
            &format!(
                "ВЫБРАТЬ Код ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Доп {}",
                direction
            ),
            &params(&[]),
        )
        .unwrap();
        assert_eq!(res.rows[0][0], Value::String("000000002".into()));
        assert_eq!(res.rows[1][0], Value::String("000000001".into()));
    }

    let null_eq = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL = NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(null_eq.rows.len(), 2);

    let null_cmp = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL < 1",
        &params(&[]),
    )
    .unwrap();
    assert!(null_cmp.rows.is_empty());

    let undef_eq = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп = Неопределено",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(undef_eq.rows, vec![vec![Value::String("000000001".into())]]);
}

#[test]
fn boolean_logic_and_not() {
    let db = demo_db();
    let posted = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Проведен = Истина",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(posted.rows, vec![vec![Value::String("00000001".into())]]);

    let not_posted = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ НЕ Проведен",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(not_posted.rows, vec![vec![Value::String("00000002".into())]]);

    let or_res = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Проведен ИЛИ Номер = \"00000002\" УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(or_res.rows.len(), 2);
}

#[test]
fn in_list_predicate_with_values_and_params() {
    let db = demo_db();
    let p = params(&[("Second", Value::String("000000002".into()))]);
    let res = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В ("000000001", &Second) УПОРЯДОЧИТЬ ПО Код"#,
        &p,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("000000001".into())],
            vec![Value::String("000000002".into())],
        ]
    );

    let one = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена IN (100)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(one.rows, vec![vec![Value::String("000000001".into())]]);

    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена В (300, 400)",
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn between_predicate_numeric_and_date() {
    let db = demo_db();
    let num = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена МЕЖДУ 100 И 200 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(num.rows, vec![vec![Value::String("000000001".into())]]);

    let both = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена BETWEEN 100 AND 250 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(both.rows.len(), 2);

    let date = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата МЕЖДУ '20270101' И '20270131'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(date.rows, vec![vec![Value::String("00000002".into())]]);

    let wrong_order = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена МЕЖДУ 250 И 100",
        &params(&[]),
    )
    .unwrap();
    assert!(wrong_order.rows.is_empty());
}

#[test]
fn like_predicate_percent_and_underscore_case_sensitive() {
    let db = demo_db();
    let under = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование ПОДОБНО "Д_мо-товар""#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        under.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );

    let pct = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование LIKE "%Тест%" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        pct.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    // Modeled slice-1 restriction: LIKE is case-sensitive.
    let lower = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование LIKE "д%""#,
        &params(&[]),
    )
    .unwrap();
    assert!(lower.rows.is_empty());
}

#[test]
fn is_null_and_is_not_null_predicates() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Undefined);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }

    let null_ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        null_ru.rows,
        vec![vec![Value::String("000000001".into())]]
    );

    let not_null_ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп ЕСТЬНЕNULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        not_null_ru.rows,
        vec![vec![Value::String("000000002".into())]]
    );

    let null_en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп IS NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(null_en.rows, null_ru.rows);

    let not_null_en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп IS NOT NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(not_null_en.rows, not_null_ru.rows);

    let literal_null = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL IS NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(literal_null.rows.len(), 2);
}

#[test]
fn left_join_emits_unmatched_rows_with_undefined_right_fields() {
    let mut db = demo_db();
    let _ = db
        .create_catalog_item("Номенклатура", "", "Неиспользуемый")
        .unwrap();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код КАК Код, Т.Номер КАК Док, Т.Цена КАК Цена
        ИЗ Номенклатура КАК Н
        ЛЕВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т
            ПО Н.Ссылка = Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Код, Док
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Док", "Цена"]);
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::String("00000001".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000001".into()),
                Value::String("00000002".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000002".into()),
                Value::Number(250.0),
            ],
            vec![
                Value::String("000000003".into()),
                Value::Undefined,
                Value::Undefined,
            ],
        ]
    );

    let english = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код
        ИЗ Номенклатура КАК Н
        LEFT JOIN Заказы.Товары КАК Т ON Н.Ссылка = Т.Номенклатура
        ГДЕ Т.Номенклатура ЕСТЬ NULL
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        english.rows,
        vec![vec![Value::String("000000003".into())]]
    );
}

#[test]
fn inner_join_matches_both_sides() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код, Т.Цена
        ИЗ Номенклатура КАК Н
        INNER JOIN Заказы.Товары КАК Т ON Н.Ссылка = Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Н.Код, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("000000001".into()), Value::Number(100.0)],
            vec![Value::String("000000001".into()), Value::Number(100.0)],
            vec![Value::String("000000002".into()), Value::Number(250.0)],
        ]
    );

    let none = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код
        ИЗ Номенклатура КАК Н
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы КАК Д ПО Н.Код = Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn chained_joins_with_two_joins() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена, Н.Наименование
        ИЗ Заказы КАК Д
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        ЛЕВОЕ СОЕДИНЕНИЕ Номенклатура КАК Н ПО Т.Номенклатура = Н.Ссылка
        УПОРЯДОЧИТЬ ПО Д.Номер, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Number(100.0),
                Value::String("Демо-товар".into()),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(100.0),
                Value::String("Демо-товар".into()),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(250.0),
                Value::String("ДТест-товар".into()),
            ],
        ]
    );
}

#[test]
fn aggregate_functions_sum_count_max_min_avg() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ
            СУММА(Т.Цена * Т.Количество) КАК Сумма,
            КОЛИЧЕСТВО(*) КАК Всего,
            КОЛИЧЕСТВО(Т.Скидка) КАК Скидки,
            МАКСИМУМ(Т.Цена) КАК Макс,
            МИНИМУМ(Т.Цена) КАК Мин,
            СРЕДНЕЕ(Т.Цена) КАК Среднее
        ИЗ Заказы.Товары КАК Т
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.columns,
        vec!["Сумма", "Всего", "Скидки", "Макс", "Мин", "Среднее"]
    );
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Number(1400.0),
            Value::Number(3.0),
            Value::Number(3.0),
            Value::Number(250.0),
            Value::Number(100.0),
            Value::Number(150.0),
        ]]
    );
}

#[test]
fn aggregate_skips_non_numeric_and_null_and_handles_empty_input() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Undefined);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ
            КОЛИЧЕСТВО(Доп) КАК Кол,
            СУММА(Доп) КАК Сум,
            СРЕДНЕЕ(Доп) КАК Ср,
            МАКСИМУМ(Доп) КАК Макс,
            МИНИМУМ(Доп) КАК Мин
        ИЗ Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Number(1.0),
            Value::Number(5.0),
            Value::Number(5.0),
            Value::Number(5.0),
            Value::Number(5.0),
        ]]
    );

    let empty = execute(
        &db,
        r#"
        ВЫБРАТЬ
            КОЛИЧЕСТВО(*) КАК Кол,
            СУММА(Цена) КАК Сум,
            СРЕДНЕЕ(Цена) КАК Ср,
            МАКСИМУМ(Цена) КАК Макс
        ИЗ Номенклатура
        ГДЕ Цена > 1000
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        empty.rows,
        vec![vec![
            Value::Number(0.0),
            Value::Number(0.0),
            Value::Undefined,
            Value::Undefined,
        ]]
    );
}

#[test]
fn group_by_multiple_groups_and_order() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк, СУММА(Т.Количество) КАК Кол
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Строк УБЫВ
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(2.0),
                Value::Number(4.0),
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1.0),
                Value::Number(4.0),
            ],
        ]
    );

    let multi = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номер, Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номер, Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Т.Номер, Т.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        multi.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(1.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(1.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1.0),
            ],
        ]
    );
}

#[test]
fn having_filters_groups_by_aggregate_and_alias() {
    let db = demo_db();
    let by_agg = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        ИМЕЮЩИЕ КОЛИЧЕСТВО(*) > 1
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_agg.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let by_alias = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        GROUP BY Т.Номенклатура
        HAVING Строк >= 2
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(by_alias.rows, by_agg.rows);
}

#[test]
fn aggregate_over_join_grouped_by_document_number() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, КОЛИЧЕСТВО(*) КАК Строк, СУММА(Т.Сумма) КАК Итого
        ИЗ Заказы КАК Д
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        СГРУППИРОВАТЬ ПО Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Number(1.0),
                Value::Number(180.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(2.0),
                Value::Number(1180.0),
            ],
        ]
    );
}

#[test]
fn query_script_via_new_query_with_grouping_still_works() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Т.Номер, КОЛИЧЕСТВО(*) КАК Строк ИЗ Заказы.Товары КАК Т СГРУППИРОВАТЬ ПО Т.Номер УПОРЯДОЧИТЬ ПО Т.Номер";
        Выборка = Запрос.Выполнить().Выбрать();
        Пока Выборка.Следующий() Цикл
            Сообщить(Выборка.Номер + " " + Строка(Выборка.Строк));
        КонецЦикла;
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["00000001 1", "00000002 2"]);
}

#[test]
fn not_in_values_and_english_infix() {
    let db = demo_db();
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В ("000000001") УПОРЯДОЧИТЬ ПО Код"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let en = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код NOT IN ("000000001") УПОРЯДОЧИТЬ ПО Код"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(en.rows, ru.rows);

    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена NOT IN (100, 250)",
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn not_in_with_parameter() {
    let db = demo_db();
    let p = params(&[("Excluded", Value::String("000000001".into()))]);
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В (&Excluded) УПОРЯДОЧИТЬ ПО Код"#,
        &p,
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let p2 = params(&[
        ("A", Value::String("000000001".into())),
        ("B", Value::String("000000002".into())),
    ]);
    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код NOT IN (&A, &B)",
        &p2,
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn not_like_patterns() {
    let db = demo_db();
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование НЕ ПОДОБНО "Д_мо-товар" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        ru.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    let en = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование NOT LIKE "%Тест%" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        en.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );
}

#[test]
fn not_between_values_and_dates() {
    let db = demo_db();
    let ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена НЕ МЕЖДУ 100 И 200",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена NOT BETWEEN 100 AND 250",
        &params(&[]),
    )
    .unwrap();
    assert!(en.rows.is_empty());

    let date = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата NOT BETWEEN '20270101' И '20270131'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(date.rows, vec![vec![Value::String("00000001".into())]]);
}

#[test]
fn balance_table_groups_dimensions_and_sums_resources() {
    let mut db = demo_db();
    if let Some(doc) = db.document_mut("Заказы", "00000002") {
        doc.tabular_rows_mut("Товары")[0].insert("Количество".into(), Value::Number(7.0));
    }
    db.post_document("Заказы", "00000002").unwrap();

    let res = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки УПОРЯДОЧИТЬ ПО Количество УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номенклатура", "Количество"]);
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(9.0),
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(4.0),
            ],
        ]
    );

    let star = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Остатки",
        &params(&[]),
    )
    .unwrap();
    assert!(star.column_index("Номенклатура").is_some());
    assert!(star.column_index("Количество").is_some());
    assert!(star.column_index("Регистратор").is_none());
}

#[test]
fn balance_table_period_filter_inclusive_and_parameter() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    // '20270101' includes doc 31.12.2026 23:00:00 and excludes 02.01.2027 10:00:00.
    let jan1 = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки('20270101') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        jan1.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let period_before = params(&[("Период", Value::Date("30.12.2026 0:00:00".into()))]);
    let none = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки(&Период)",
        &period_before,
    )
    .unwrap();
    assert!(none.rows.is_empty());

    let period_after = params(&[("Период", Value::String("02.01.2027 10:00:00".into()))]);
    let all = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ РегистрНакопления.ОстаткиТоваров.Остатки(&Период) УПОРЯДОЧИТЬ ПО Номенклатура",
        &period_after,
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
    assert_eq!(all.rows[0][1], Value::Number(4.0));
    assert_eq!(all.rows[1][1], Value::Number(4.0));

    let bad = execute(
        &db,
        "ВЫБРАТЬ Номенклатура ИЗ ОстаткиТоваров.Остатки(20270101)",
        &params(&[]),
    );
    assert!(matches!(bad, Err(QueryError::Unsupported(_))));
}

#[test]
fn balance_table_alias_where_order_and_full_spelling() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();
    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000001")),
    )]);
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ О.Номенклатура, О.Количество КАК Кол
        ИЗ РегистрНакопления.ОстаткиТоваров.Остатки КАК О
        ГДЕ О.Номенклатура = &Ном
        УПОРЯДОЧИТЬ ПО Кол УБЫВ
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номенклатура", "Кол"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(4.0),
        ]]
    );

    let all = execute(
        &db,
        r#"
        ВЫБРАТЬ О.Номенклатура, О.Количество КАК Кол
        ИЗ ОстаткиТоваров.Остатки КАК О
        УПОРЯДОЧИТЬ ПО Кол УБЫВ, О.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
}

#[test]
fn right_join_matched_and_unmatched_rows() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        ПРАВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы КАК Д
            ПО Н.Код = "000000002" И Д.Номер = "00000002"
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Код"]);
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Undefined],
            vec![
                Value::String("00000002".into()),
                Value::String("000000002".into()),
            ],
        ]
    );
}

#[test]
fn right_join_english_all_unmatched_rows() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        RIGHT OUTER JOIN Заказы КАК Д ON Н.Код = Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Undefined],
            vec![Value::String("00000002".into()), Value::Undefined],
        ]
    );
}

#[test]
fn full_join_emits_unmatched_rows_on_both_sides() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        ПОЛНОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы КАК Д
            ПО Н.Наименование = "Демо-товар" И Д.Номер = "00000001"
        УПОРЯДОЧИТЬ ПО Н.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Код"]);
    assert_eq!(
        res.rows,
        vec![
            // matched pair
            vec![
                Value::String("00000001".into()),
                Value::String("000000001".into()),
            ],
            // unmatched left row (Номенклатура.000000002)
            vec![Value::Undefined, Value::String("000000002".into())],
            // unmatched right row (Заказы.00000002)
            vec![Value::String("00000002".into()), Value::Undefined],
        ]
    );

    // English spelling with FULL JOIN and no OUTER.
    let all = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        FULL JOIN Заказы КАК Д ON Н.Код = Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер, Н.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 4);
}

#[test]
fn comma_separated_sources_form_cross_join() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Н.Код, Д.Номер ИЗ Номенклатура КАК Н, Заказы КАК Д УПОРЯДОЧИТЬ ПО Н.Код, Д.Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::String("00000001".into())
            ],
            vec![
                Value::String("000000001".into()),
                Value::String("00000002".into())
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000001".into())
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000002".into())
            ],
        ]
    );

    let filtered = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код, Д.Номер
        ИЗ Номенклатура КАК Н, Заказы КАК Д
        ГДЕ Н.Код = "000000002" И Д.Номер = "00000002"
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        filtered.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::String("00000002".into())
        ]]
    );

    // Comma source after an explicit JOIN: cross-join the joined result.
    let chained = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        , Номенклатура КАК Н
        ГДЕ Д.Номер = "00000002" И Н.Код = "000000001"
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(chained.rows.len(), 2);
}

#[test]
fn negated_predicates_work_in_having_and_on() {
    let db = demo_db();
    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000002")),
    )]);
    let having = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        ИМЕЮЩИЕ Т.Номенклатура НЕ В (&Ном)
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(
        having.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let on = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т
            ПО Д.Номер = Т.Номер И Т.Цена НЕ МЕЖДУ 200 И 300
        УПОРЯДОЧИТЬ ПО Д.Номер, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        on.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Number(100.0)],
            vec![Value::String("00000002".into()), Value::Number(100.0)],
        ]
    );
}

#[test]
fn subquery_in_from_with_filter_and_expression() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Код, Т.Цена * 2 КАК Удвоенная
        ИЗ (ВЫБРАТЬ Код, Цена ИЗ Номенклатура ГДЕ Цена >= 200) КАК Т
        УПОРЯДОЧИТЬ ПО Т.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Удвоенная"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::Number(500.0)
        ]]
    );

    // Nested subquery sources.
    let nested = execute(
        &db,
        r#"
        ВЫБРАТЬ В.Код
        ИЗ (ВЫБРАТЬ Т.Код ИЗ (ВЫБРАТЬ Код, Цена ИЗ Номенклатура) КАК Т ГДЕ Т.Цена = 100) КАК В
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nested.rows, vec![vec![Value::String("000000001".into())]]);
}

#[test]
fn subquery_as_join_source_with_parameter() {
    let db = demo_db();
    let p = params(&[("Мин", Value::Number(200.0))]);
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ (
            ВЫБРАТЬ Номер, Цена ИЗ Заказы.Товары ГДЕ Цена >= &Мин
        ) КАК Т ПО Д.Номер = Т.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Undefined],
            vec![
                Value::String("00000002".into()),
                Value::Number(250.0)
            ],
        ]
    );
}

#[test]
fn subquery_in_where_in_and_not_in() {
    let db = demo_db();
    let sql = r#"
        ВЫБРАТЬ Наименование
        ИЗ Номенклатура
        ГДЕ Код В (
            ВЫБРАТЬ Н.Код
            ИЗ Заказы.Товары КАК Т
            ВНУТРЕННЕЕ СОЕДИНЕНИЕ Номенклатура КАК Н
                ПО Т.Номенклатура = Н.Ссылка
            ГДЕ Т.Цена >= 200
        )
        УПОРЯДОЧИТЬ ПО Наименование
    "#;
    let res = execute(&db, sql, &params(&[])).unwrap();
    assert_eq!(
        res.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    let negated = execute(
        &db,
        r#"
        ВЫБРАТЬ Наименование
        ИЗ Номенклатура
        ГДЕ Наименование НЕ В (
            ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Цена >= 200
        )
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        negated.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );

    // Empty subquery result: IN is false, NOT IN is true.
    let empty_in = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В (ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена > 1000)",
        &params(&[]),
    )
    .unwrap();
    assert!(empty_in.rows.is_empty());
    let empty_not_in = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В (ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена > 1000) УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_not_in.rows.len(), 2);
}

#[test]
fn subquery_errors_propagate() {
    let db = demo_db();
    // IN subquery returning more than one column.
    let multi = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В (ВЫБРАТЬ Код, Цена ИЗ Номенклатура)",
        &params(&[]),
    );
    assert!(matches!(multi, Err(QueryError::Syntax(_))));

    // Unknown field inside a FROM subquery.
    let bad_field = execute(
        &db,
        "ВЫБРАТЬ * ИЗ (ВЫБРАТЬ НетПоля ИЗ Номенклатура) КАК Т",
        &params(&[]),
    );
    assert!(matches!(bad_field, Err(QueryError::UnknownField(_))));

    // Unclosed subquery paren.
    let unclosed = execute(&db, "ВЫБРАТЬ * ИЗ (ВЫБРАТЬ Код ИЗ Номенклатура КАК Т", &params(&[]));
    assert!(matches!(unclosed, Err(QueryError::Syntax(_))));
}

#[test]
fn turnover_virtual_table_period_bounds() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let nom2 = Value::Ref(Ref::new("Номенклатура", "000000002"));

    // No arguments: all movements (doc1 + posted doc2).
    let all = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.columns, vec!["Номенклатура", "Количество"]);
    assert_eq!(
        all.rows,
        vec![
            vec![nom1.clone(), Value::Number(4.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Explicit period: only January movements (posted doc2).
    let january = execute(
        &db,
        "ВЫБРАТЬ О.Номенклатура, О.Количество ИЗ РегистрНакопления.ОстаткиТоваров.Обороты('20270101', '20270131') КАК О УПОРЯДОЧИТЬ ПО О.Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        january.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Omitted start: only doc1 (31.12.2026 23:00).
    let early = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, '20270101')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(early.rows, vec![vec![nom1.clone(), Value::Number(2.0)]]);

    // Omitted end: only doc2 (02.01.2027 10:00).
    let late = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20270101', ) УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        late.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Bounds are inclusive to the second.
    let exact = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261231230000', '20261231230000')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(exact.rows, vec![vec![nom1.clone(), Value::Number(2.0)]]);

    // Reversed bounds yield no rows.
    let reversed = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты('20270201', '20270101')",
        &params(&[]),
    )
    .unwrap();
    assert!(reversed.rows.is_empty());

    // English virtual table name and parameter expression.
    let p = params(&[("Начало", Value::String("01.01.2027".into()))]);
    let english = execute(
        &db,
        "ВЫБРАТЬ Количество ИЗ ОстаткиТоваров.Turnovers(&Начало, '20270131') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    );
    assert!(matches!(english, Err(QueryError::Unsupported(_))));
    let param = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(&Начало, '20270131') УПОРЯДОЧИТЬ ПО Номенклатура",
        &p,
    )
    .unwrap();
    assert_eq!(
        param.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Arity checks.
    let too_many_balance = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Остатки('20270101', '20270131')",
        &params(&[]),
    );
    assert!(matches!(too_many_balance, Err(QueryError::Unsupported(_))));
    let too_many_turnover = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты('20270101', '20270131', \"Месяц\", 0)",
        &params(&[]),
    );
    assert!(matches!(too_many_turnover, Err(QueryError::Unsupported(_))));
}

#[test]
fn turnover_virtual_table_periodicity() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let nom2 = Value::Ref(Ref::new("Номенклатура", "000000002"));
    let doc1 = Value::Ref(Ref::new("Заказы", "00000001"));
    let doc2 = Value::Ref(Ref::new("Заказы", "00000002"));

    // Monthly buckets: doc1 (31.12.2026) and doc2 (02.01.2027) fall in
    // different months; Период is the first day of the bucket at 00:00:00.
    let monthly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261201', '20270131', Месяц) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(monthly.columns, vec!["Период", "Номенклатура", "Количество"]);
    assert_eq!(
        monthly.rows,
        vec![
            vec![
                Value::Date("01.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Quarter and year bucket starts.
    let quarterly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261001', '20270331', Квартал) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        quarterly.rows,
        vec![
            vec![
                Value::Date("01.10.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );
    let yearly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20260101', '20271231', \"Год\") УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        yearly.rows,
        vec![
            vec![
                Value::Date("01.01.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Daily buckets.
    let daily = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , День) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        daily.rows,
        vec![
            vec![
                Value::Date("31.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("02.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("02.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Weekly buckets start on Monday: 31.12.2026 (Thu) and 02.01.2027 (Sat)
    // share the week starting 28.12.2026, so their amounts are summed.
    let weekly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Неделя) УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        weekly.rows,
        vec![
            vec![
                Value::Date("28.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(4.0),
            ],
            vec![
                Value::Date("28.12.2026 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // English periodicity name and periodicity from a query parameter.
    let p = params(&[("Период", Value::String("Месяц".into()))]);
    let by_param = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261201', '20270131', &Период) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &p,
    )
    .unwrap();
    assert_eq!(by_param.rows, monthly.rows);
    let english = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Turnovers('20261201', '20270131', Month) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, monthly.rows);

    // Periodicity "Регистратор": rows are grouped per registrar and dimension,
    // exposed via the `Регистратор` column instead of `Период`.
    let by_registrar = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Регистратор) УПОРЯДОЧИТЬ ПО Номенклатура, Регистратор",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_registrar.columns,
        vec!["Регистратор", "Номенклатура", "Количество"]
    );
    assert_eq!(
        by_registrar.rows,
        vec![
            vec![doc1.clone(), nom1.clone(), Value::Number(2.0)],
            vec![doc2.clone(), nom1.clone(), Value::Number(2.0)],
            vec![doc2.clone(), nom2.clone(), Value::Number(4.0)],
        ]
    );

    // `Авто` is modeled as `Регистратор`.
    let auto = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Авто) УПОРЯДОЧИТЬ ПО Номенклатура, Регистратор",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(auto.columns, by_registrar.columns);
    assert_eq!(auto.rows, by_registrar.rows);

    // Unknown periodicity / non-string expression are modeled errors.
    let unknown = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты(, , Век)",
        &params(&[]),
    );
    assert!(matches!(unknown, Err(QueryError::Unsupported(_))));
    let numeric = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты(, , 123)",
        &params(&[]),
    );
    assert!(matches!(numeric, Err(QueryError::Unsupported(_))));
}

#[test]
fn order_by_complex_expressions_and_select_aliases() {
    let db = demo_db();

    // Order by an expression over an output alias.
    let by_alias_expr = execute(
        &db,
        "ВЫБРАТЬ Код, Цена * 2 КАК Удвоенная ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Удвоенная * -1",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_alias_expr.rows,
        vec![
            vec![Value::String("000000002".into()), Value::Number(500.0)],
            vec![Value::String("000000001".into()), Value::Number(200.0)],
        ]
    );

    // Plain source-field arithmetic in ORDER BY with DESC.
    let by_field_expr = execute(
        &db,
        "ВЫБРАТЬ Код, Цена ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Цена + 1000 * (1 - 1) УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_field_expr.rows,
        vec![
            vec![Value::String("000000002".into()), Value::Number(250.0)],
            vec![Value::String("000000001".into()), Value::Number(100.0)],
        ]
    );

    // Multiple ORDER BY keys mixing complex expressions and aliases.
    let tabular = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номер, Т.Цена * Т.Количество КАК Сумма
        ИЗ Заказы.Товары КАК Т
        УПОРЯДОЧИТЬ ПО Сумма + 0, Т.Цена УБЫВ
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        tabular.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Number(200.0)],
            vec![Value::String("00000002".into()), Value::Number(200.0)],
            vec![Value::String("00000002".into()), Value::Number(1000.0)],
        ]
    );

    // An unknown name inside a complex ORDER BY expression is still rejected.
    let bad = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура УПОРЯДОЧИТЬ ПО НетПоля + 1",
        &params(&[]),
    );
    assert!(matches!(bad, Err(QueryError::UnknownField(_))));
}

#[test]
fn order_by_grouped_aggregate_aliases_in_expressions() {
    let db = demo_db();
    let sql = r#"
        ВЫБРАТЬ
            Т.Номенклатура,
            СУММА(Т.Цена * Т.Количество) КАК Стоимость
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Стоимость + 0
    "#;
    let asc = execute(&db, sql, &params(&[])).unwrap();
    assert_eq!(
        asc.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(400.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1000.0)
            ],
        ]
    );

    let desc = execute(
        &db,
        r#"
        ВЫБРАТЬ
            Т.Номенклатура,
            СУММА(Т.Цена * Т.Количество) КАК Стоимость
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО -Стоимость
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        desc.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1000.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(400.0)
            ],
        ]
    );

    // Aggregate expression directly inside ORDER BY.
    let by_agg = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, СУММА(Т.Количество) КАК Кол
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО МАКСИМУМ(Т.Цена) УБЫВ, Т.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_agg.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(4.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(4.0)
            ],
        ]
    );
}

fn db_with_currency_register(periodic: bool) -> Db {
    let mut config = demo_configuration();
    let mut reg = demo_information_register();
    reg.periodic = periodic;
    config.objects.push(reg);
    Db::new(config)
}

fn add_rate(
    db: &mut Db,
    period: Option<&str>,
    currency: &str,
    rate: f64,
    multiplicity: f64,
) {
    let mut dims = BTreeMap::new();
    dims.insert("Валюта".into(), Value::String(currency.into()));
    let mut resources = BTreeMap::new();
    resources.insert("Курс".into(), Value::Number(rate));
    resources.insert("Кратность".into(), Value::Number(multiplicity));
    db.write_information_record(
        "КурсыВалют",
        InformationRecord {
            period: period.map(|s| s.to_string()),
            dims,
            resources,
        },
    )
    .unwrap();
}

#[test]
fn information_register_direct_read_and_replacement() {
    let mut db = db_with_currency_register(true);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut db, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    // Same period + dimensions replaces the existing record.
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 73.0, 1.0);
    assert_eq!(db.information_records("КурсыВалют").len(), 3);

    let all = execute(
        &db,
        "ВЫБРАТЬ Период, Валюта, Курс, Кратность ИЗ КурсыВалют УПОРЯДОЧИТЬ ПО Валюта, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        all.columns,
        vec![
            "Период".to_string(),
            "Валюта".to_string(),
            "Курс".to_string(),
            "Кратность".to_string()
        ]
    );
    assert_eq!(
        all.rows,
        vec![
            vec![
                Value::Date("05.01.2027 00:00:00".into()),
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Number(10.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                Value::String("USD".into()),
                Value::Number(70.0),
                Value::Number(1.0),
            ],
            vec![
                Value::Date("10.01.2027 00:00:00".into()),
                Value::String("USD".into()),
                Value::Number(73.0),
                Value::Number(1.0),
            ],
        ]
    );

    // Prefixed direct reads (`ИнформационныйРегистр.` / `InformationRegister.`).
    let prefixed = execute(
        &db,
        "ВЫБРАТЬ Р.Курс КАК К2 ИЗ ИнформационныйРегистр.КурсыВалют КАК Р ГДЕ Р.Валюта = \"USD\" УПОРЯДОЧИТЬ ПО Р.Период УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        prefixed.rows,
        vec![
            vec![Value::Number(73.0)],
            vec![Value::Number(70.0)],
        ]
    );
    let english = execute(
        &db,
        "ВЫБРАТЬ К.Кратность ИЗ InformationRegister.КурсыВалют КАК К ГДЕ К.Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::Number(10.0)]]);

    // Bare register name also works as a namespace.
    let bare_ns = execute(
        &db,
        "ВЫБРАТЬ КурсыВалют.Курс ИЗ КурсыВалют ГДЕ Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(bare_ns.rows, vec![vec![Value::Number(80.0)]]);

    // Unknown prefixed names and non-register slices remain unknown tables.
    let unknown_reg = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ИнформационныйРегистр.НетРегистра",
        &params(&[]),
    );
    assert!(matches!(unknown_reg, Err(QueryError::UnknownTable(_))));
    let unknown_slice = execute(
        &db,
        "ВЫБРАТЬ * ИЗ Номенклатура.СрезПоследних",
        &params(&[]),
    );
    assert!(matches!(unknown_slice, Err(QueryError::UnknownTable(_))));

    // Core write errors: missing object / not an information register.
    let missing = db.write_information_record(
        "НетРегистра",
        InformationRecord {
            period: None,
            dims: BTreeMap::new(),
            resources: BTreeMap::new(),
        },
    );
    assert!(matches!(missing, Err(DbError::ObjectNotFound(_))));
    let not_register = db.write_information_record(
        "Номенклатура",
        InformationRecord {
            period: None,
            dims: BTreeMap::new(),
            resources: BTreeMap::new(),
        },
    );
    assert!(matches!(not_register, Err(DbError::NotARegister(_))));
}

#[test]
fn information_register_slices_last_first() {
    let mut db = db_with_currency_register(true);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut db, Some("20.01.2027 00:00:00"), "USD", 75.0, 1.0);
    add_rate(&mut db, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    add_rate(&mut db, Some("15.01.2027 00:00:00"), "EUR", 82.0, 10.0);

    // СрезПоследних with an inclusive date bound: latest record <= bound per dimension.
    let last_bound = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Период ИЗ КурсыВалют.СрезПоследних('20270112') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_bound.rows,
        vec![
            vec![
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Date("05.01.2027 00:00:00".into()),
            ],
            vec![
                Value::String("USD".into()),
                Value::Number(72.0),
                Value::Date("10.01.2027 00:00:00".into()),
            ],
        ]
    );

    // The bound itself is included (record exactly at the bound).
    let last_exact = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних('20270110000000') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_exact.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // Bound before any record -> empty result.
    let last_empty = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20261231')",
        &params(&[]),
    )
    .unwrap();
    assert!(last_empty.rows.is_empty());

    // No argument: latest record overall per dimension.
    let last_all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних() УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_all.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(82.0)],
            vec![Value::String("USD".into()), Value::Number(75.0)],
        ]
    );

    // Bound from a query parameter.
    let last_param = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних(&Дата) УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[("Дата", Value::Date("12.01.2027".into()))]),
    )
    .unwrap();
    assert_eq!(
        last_param.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // СрезПервых: earliest record >= bound per dimension.
    let first_bound = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Период ИЗ КурсыВалют.СрезПервых('20270111') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_bound.rows,
        vec![
            vec![
                Value::String("EUR".into()),
                Value::Number(82.0),
                Value::Date("15.01.2027 00:00:00".into()),
            ],
            vec![
                Value::String("USD".into()),
                Value::Number(75.0),
                Value::Date("20.01.2027 00:00:00".into()),
            ],
        ]
    );

    // Inclusive lower bound.
    let first_exact = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПервых('20270110') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_exact.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(82.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // No argument: earliest record overall per dimension.
    let first_all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПервых() УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_all.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(70.0)],
        ]
    );

    // Prefixed and English slice names.
    let prefixed = execute(
        &db,
        "ВЫБРАТЬ К.Курс ИЗ ИнформационныйРегистр.КурсыВалют.СрезПоследних('20270112') КАК К ГДЕ К.Валюта = \"USD\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(prefixed.rows, vec![vec![Value::Number(72.0)]]);
    let english = execute(
        &db,
        "ВЫБРАТЬ Курс ИЗ КурсыВалют.SliceLast('20270112') ГДЕ Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::Number(80.0)]]);

    // Too many arguments, numeric periods and invalid dates are modeled errors.
    let too_many = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20270112', '20270113')",
        &params(&[]),
    );
    assert!(matches!(too_many, Err(QueryError::Unsupported(_))));
    let numeric_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних(20270112)",
        &params(&[]),
    );
    assert!(matches!(numeric_period, Err(QueryError::Unsupported(_))));
    let invalid_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних(\"не дата\")",
        &params(&[]),
    );
    assert!(matches!(invalid_period, Err(QueryError::Unsupported(_))));
}

#[test]
fn non_periodic_information_register() {
    let mut db = db_with_currency_register(false);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    // Non-periodic records ignore the supplied period and are keyed by dimensions.
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 71.0, 1.0);
    add_rate(&mut db, None, "EUR", 80.0, 10.0);
    assert_eq!(db.information_records("КурсыВалют").len(), 2);
    assert!(db
        .information_records("КурсыВалют")
        .iter()
        .all(|r| r.period.is_none()));

    // No standard Период column for non-periodic registers.
    let all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Кратность ИЗ КурсыВалют",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        all.columns,
        vec![
            "Валюта".to_string(),
            "Курс".to_string(),
            "Кратность".to_string()
        ]
    );
    assert_eq!(
        all.rows,
        vec![
            vec![
                Value::String("USD".into()),
                Value::Number(71.0),
                Value::Number(1.0),
            ],
            vec![
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Number(10.0),
            ],
        ]
    );
    let period_field = execute(
        &db,
        "ВЫБРАТЬ Период ИЗ КурсыВалют",
        &params(&[]),
    );
    assert!(matches!(period_field, Err(QueryError::UnknownField(_))));

    // Slice without an argument returns records in insertion order.
    let slice = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        slice.rows,
        vec![
            vec![Value::String("USD".into()), Value::Number(71.0)],
            vec![Value::String("EUR".into()), Value::Number(80.0)],
        ]
    );

    // A period argument is not supported for a non-periodic register.
    let with_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20270112')",
        &params(&[]),
    );
    assert!(matches!(with_period, Err(QueryError::Unsupported(_))));

    // Direct source arguments are rejected.
    let direct_args = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют('20270112')",
        &params(&[]),
    );
    assert!(matches!(direct_args, Err(QueryError::Unsupported(_))));
}
