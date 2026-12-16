//! Tests for the standard library additions kept separate from `interp.rs`.

use super::run_module;
use crate::core::Value;

#[test]
fn string_utility_functions() {
    let res = run_module(
        r#"Стр = "первая" + Символ(10) + "вторая" + Символ(10) + "третья";
        Строка2 = СтрПолучитьСтроку(Стр, 2);
        Строка0 = СтрПолучитьСтроку(Стр, 0);
        Строка9 = СтрПолучитьСтроку(Стр, 9);
        Кол = СтрЧислоВхождений("абаба", "аб");
        КолПусто = СтрЧислоВхождений("абаба", "");
        Нач = СтрНачинаетсяС("Товар", "Тов");
        НачНет = СтрНачинаетсяС("Товар", "вар");
        Кон = СтрЗаканчиваетсяНа("Товар", "вар");
        КонНет = СтрЗаканчиваетсяНа("Товар", "Тов");
        Пусто = ПустаяСтрока("   ");
        НеПусто = ПустаяСтрока(" x ");
        Буква = Символ(65);
        НетБуквы = Символ(1114112);
        "#,
    )
    .expect("run stdlib module");

    assert_eq!(res.globals["строка2"], Value::String("вторая".into()));
    assert_eq!(res.globals["строка0"], Value::String(String::new()));
    assert_eq!(res.globals["строка9"], Value::String(String::new()));
    assert_eq!(res.globals["кол"], Value::Number(2.0));
    assert_eq!(res.globals["колпусто"], Value::Number(0.0));
    assert_eq!(res.globals["нач"], Value::Bool(true));
    assert_eq!(res.globals["начнет"], Value::Bool(false));
    assert_eq!(res.globals["кон"], Value::Bool(true));
    assert_eq!(res.globals["коннет"], Value::Bool(false));
    assert_eq!(res.globals["пусто"], Value::Bool(true));
    assert_eq!(res.globals["непусто"], Value::Bool(false));
    assert_eq!(res.globals["буква"], Value::String("A".into()));
    assert_eq!(res.globals["нетбуквы"], Value::String(String::new()));
}
