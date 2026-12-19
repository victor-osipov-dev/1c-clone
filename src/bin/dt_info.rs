//! CLI inspector for 1C infobase dumps (`.dt`).
//!
//! Usage:
//!   dt_info <path-to-dt>              configuration summary (objects by kind)
//!   dt_info <path-to-dt> <folder>     rows of a file store (`Config`, `Params`, ...)
//!   dt_info <path-to-dt> rows [N]     row counts per data table (N shown, default 12)

use clone1c_rust::core::Value;
use clone1c_rust::meta::loader::{load_configuration_from_dt, load_dt_database, load_dt_plans};
use clone1c_rust::meta::ObjectKind;
use clone1c_rust::storage::dt::{read_dt_folder, DtReader, DtValue};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::BufReader;

fn describe_value(value: &Option<DtValue>) -> String {
    match value {
        None => "null".to_string(),
        Some(DtValue::Num(n)) => n.to_string(),
        Some(DtValue::Str(s)) => format!("{:?}", s),
        Some(DtValue::Bin(b)) => format!("bin({})", b.len()),
        Some(DtValue::Guid(g)) => format!(
            "guid({})",
            g[..4]
                .iter()
                .map(|x| format!("{:02x}", x))
                .collect::<String>()
        ),
        Some(DtValue::List(items)) => format!("list({})", items.len()),
    }
}

fn describe_row(row: Option<&Vec<Option<DtValue>>>) -> String {
    match row {
        None => String::new(),
        Some(values) => values
            .iter()
            .take(8)
            .map(describe_value)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: dt_info <path-to-dt> [folder|rows]");
        std::process::exit(2);
    }
    let path = &args[1];
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };

    if let Some(folder) = args.get(2) {
        if folder == "import" {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            let started = std::time::Instant::now();
            match load_dt_database(&mut file) {
                Ok((config, db, tables)) => {
                    let objects_with_modules = config
                        .objects
                        .iter()
                        .filter(|o| !o.module.trim().is_empty())
                        .count();
                    let forms_with_modules: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter(|f| !f.module.trim().is_empty())
                        .count();
                    let total_forms: usize =
                        config.objects.iter().map(|o| o.forms.len()).sum();
                    let forms_with_layout: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter(|f| f.layout.is_some())
                        .count();
                    let layout_elements: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter_map(|f| f.layout.as_ref())
                        .map(|l| l.elements.len())
                        .sum();
                    let layout_events: usize = config
                        .objects
                        .iter()
                        .flat_map(|o| o.forms.iter())
                        .filter_map(|f| f.layout.as_ref())
                        .map(|l| l.events.len())
                        .sum();
                    println!(
                        "imported: objects={} mapped_tables={} objects_with_modules={} forms={} forms_with_modules={} forms_with_layout={} layout_elements={} layout_events={}",
                        config.objects.len(),
                        tables.len(),
                        objects_with_modules,
                        total_forms,
                        forms_with_modules,
                        forms_with_layout,
                        layout_elements,
                        layout_events
                    );
                    let mut catalogs: Vec<(usize, &str)> = Vec::new();
                    let mut documents: Vec<(usize, &str)> = Vec::new();
                    let mut infos: Vec<(usize, &str)> = Vec::new();
                    let mut movements: Vec<(usize, &str)> = Vec::new();
                    for plan in &tables {
                        match plan.kind {
                            ObjectKind::Catalog => catalogs.push((
                                db.catalog_items(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::Document => documents.push((
                                db.documents(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::InformationRegister => infos.push((
                                db.information_records(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            ObjectKind::AccumulationRegister => movements.push((
                                db.register_movements(&plan.object).len(),
                                plan.object.as_str(),
                            )),
                            _ => {}
                        }
                    }
                    let catalog_total: usize = catalogs.iter().map(|c| c.0).sum();
                    let document_total: usize = documents.iter().map(|d| d.0).sum();
                    let info_total: usize = infos.iter().map(|i| i.0).sum();
                    let movement_total: usize = movements.iter().map(|m| m.0).sum();
                    let period_total: usize = tables
                        .iter()
                        .filter(|p| p.kind == ObjectKind::InformationRegister)
                        .map(|p| {
                            db.information_records(&p.object)
                                .iter()
                                .filter(|r| r.period.is_some())
                                .count()
                        })
                        .sum();
                    let constant_total = db
                        .constants
                        .values()
                        .filter(|v| !matches!(v, Value::Undefined))
                        .count();
                    let enumeration_values: usize =
                        db.enumerations.values().map(|v| v.len()).sum();
                    let catalog_tabular_rows: usize = db
                        .catalogs
                        .values()
                        .flat_map(|items| items.iter())
                        .map(|item| item.tabular.values().map(Vec::len).sum::<usize>())
                        .sum();
                    let document_tabular_rows: usize = db
                        .documents
                        .values()
                        .flat_map(|docs| docs.iter())
                        .map(|doc| doc.tabular.values().map(Vec::len).sum::<usize>())
                        .sum();
                    let plan_tabular_sections: usize =
                        tables.iter().map(|t| t.tabular.len()).sum();
                    println!(
                        "db: catalog_items={} documents={} information_records={} periods={} movements={} constants={} enumeration_values={} catalog_tabular_rows={} document_tabular_rows={} plan_tabular_sections={}",
                        catalog_total,
                        document_total,
                        info_total,
                        period_total,
                        movement_total,
                        constant_total,
                        enumeration_values,
                        catalog_tabular_rows,
                        document_tabular_rows,
                        plan_tabular_sections
                    );
                    if let Some((enum_name, values)) = db
                        .enumerations
                        .iter()
                        .find(|(_, values)| !values.is_empty())
                    {
                        if let Some(Value::Ref(first)) = values.first() {
                            println!(
                                "  enum sample {}: {} values, first key {}",
                                enum_name,
                                values.len(),
                                first.key
                            );
                        }
                    }
                    catalogs.sort_by_key(|c| std::cmp::Reverse(c.0));
                    for (count, name) in catalogs.iter().take(10) {
                        println!("  {:>6} items  {}", count, name);
                    }
                    documents.sort_by_key(|d| std::cmp::Reverse(d.0));
                    for (count, name) in documents.iter() {
                        println!("  {:>6} docs   {}", count, name);
                    }
                    infos.sort_by_key(|i| std::cmp::Reverse(i.0));
                    for (count, name) in infos.iter().take(5) {
                        println!("  {:>6} infos  {}", count, name);
                    }
                    movements.sort_by_key(|m| std::cmp::Reverse(m.0));
                    for (count, name) in movements.iter().take(5) {
                        println!("  {:>6} moves  {}", count, name);
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            }
            println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
            return;
        }
        if folder == "plans" {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            match load_dt_plans(&mut file) {
                Ok(plans) => {
                    let (config, schema, tables) =
                        (&plans.config, &plans.schema, &plans.tables);
                    let planned: HashSet<&str> =
                        tables.iter().map(|t| t.table.as_str()).collect();
                    let owner = |name: &str| {
                        tables
                            .iter()
                            .find(|t| t.table == name)
                            .map(|t| t.object.clone())
                            .unwrap_or_default()
                    };
                    let mut unplanned = 0usize;
                    for table in &schema.tables {
                        if !table.name.starts_with("Document") {
                            continue;
                        }
                        let planned_here = planned.contains(table.name.as_str());
                        if !planned_here {
                            unplanned += 1;
                        }
                        println!(
                            "{} {:14} {}",
                            if planned_here { "planned  " } else { "UNPLANNED" },
                            table.name,
                            owner(&table.name)
                        );
                    }
                    let planned_objects: HashSet<&str> =
                        tables.iter().map(|t| t.object.as_str()).collect();
                    let mut kind_stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
                    for o in &config.objects {
                        let entry = kind_stats.entry(format!("{:?}", o.kind)).or_default();
                        entry.0 += 1;
                        if planned_objects.contains(o.name.as_str()) {
                            entry.1 += 1;
                        }
                    }
                    println!(
                        "config_objects={} plans={} plan_tables={} unplanned={}",
                        config.objects.len(),
                        tables.len(),
                        planned.len(),
                        unplanned
                    );
                    println!("kinds (objects, planned): {:?}", kind_stats);
                    let missing: Vec<&str> = config
                        .objects
                        .iter()
                        .filter(|o| o.kind == ObjectKind::Document)
                        .map(|o| o.name.as_str())
                        .filter(|name| !planned_objects.contains(name))
                        .collect();
                    println!("document objects without a plan: {}", missing.len());
                    for name in missing {
                        println!("  {}", name);
                        match plans
                            .mappings
                            .iter()
                            .find(|m| m.kind == "Document" && m.name == name)
                        {
                            Some(m) => println!(
                                "    mapping: {} -> {} guid {} ({})",
                                m.canonical_name, m.table_name, m.object_guid, m.source_file
                            ),
                            None => println!("    mapping: none"),
                        }
                        match plans.config_guids.iter().find(|g| g.object_name == name) {
                            Some(g) => {
                                println!(
                                    "    config guid: {} (type {})",
                                    g.object_guid, g.type_guid
                                );
                                let db = plans.db_names.iter().find(|e| {
                                    e.guid.eq_ignore_ascii_case(&g.object_guid)
                                        && e.name.eq_ignore_ascii_case("Document")
                                });
                                match db {
                                    Some(e) => println!("    DBNames: {}{}", e.name, e.id),
                                    None => println!("    DBNames: none"),
                                }
                            }
                            None => println!("    config guid: none"),
                        }
                    }
                    // GUID formats: compare the DBNames entries of the tables
                    // that have no plan with the CONFIG object GUIDs above.
                    let unplanned_ids: HashSet<u32> = schema
                        .tables
                        .iter()
                        .filter(|t| {
                            t.name.starts_with("Document")
                                && t.name[8..].chars().all(|c| c.is_ascii_digit())
                                && !planned.contains(t.name.as_str())
                        })
                        .filter_map(|t| t.name[8..].parse().ok())
                        .collect();
                    println!("DBNames Document entries for unplanned tables:");
                    for e in plans.db_names.iter().filter(|e| {
                        e.name.eq_ignore_ascii_case("Document") && unplanned_ids.contains(&e.id)
                    }) {
                        println!("  {}{} guid {}", e.name, e.id, e.guid);
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            }
            return;
        }
        if folder == "rows" {
            let max_tables: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(12);
            let mut counts: Vec<usize> = Vec::new();
            let mut first: Vec<Option<Vec<Option<DtValue>>>> = Vec::new();
            let started = std::time::Instant::now();
            let result = DtReader::new(BufReader::new(file)).and_then(|reader| {
                reader.read_database(|index, row| {
                    if counts.len() <= index {
                        counts.resize(index + 1, 0);
                        first.resize(index + 1, None);
                    }
                    counts[index] += 1;
                    if first[index].is_none() {
                        first[index] = Some(row);
                    }
                    Ok(())
                })
            });
            let names = match result {
                Ok(names) => names,
                Err(e) => {
                    eprintln!("error: {}", e);
                    std::process::exit(1);
                }
            };
            let total: usize = counts.iter().sum();
            let non_empty = counts.iter().filter(|c| **c > 0).count();
            println!(
                "database rows: tables={} non_empty={} rows={}",
                names.len(),
                non_empty,
                total
            );
            let mut order: Vec<usize> = (0..counts.len()).filter(|i| counts[*i] > 0).collect();
            order.sort_by_key(|i| std::cmp::Reverse(counts[*i]));
            for index in order.into_iter().take(max_tables) {
                let name = names.get(index).map(String::as_str).unwrap_or("?");
                println!(
                    "  {:>6} rows  {:32} {}",
                    counts[index],
                    name,
                    describe_row(first[index].as_ref())
                );
            }
            println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
            return;
        }
        match read_dt_folder(BufReader::new(file), folder) {
            Ok(entries) => {
                let total: usize = entries.iter().map(|e| e.data.len()).sum();
                println!("folder {}: rows={} bytes={}", folder, entries.len(), total);
                for entry in entries.iter().take(20) {
                    println!("  {:>10} {}", entry.data.len(), entry.name);
                }
                if entries.len() > 20 {
                    println!("  ... {} more", entries.len() - 20);
                }
            }
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
        return;
    }

    let started = std::time::Instant::now();
    match load_configuration_from_dt(BufReader::new(file)) {
        Ok(config) => {
            println!(
                "configuration: name={:?} synonym={:?} version={} objects={}",
                config.name,
                config.synonym,
                config.version,
                config.objects.len()
            );
            let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
            for object in &config.objects {
                *by_kind.entry(format!("{:?}", object.kind)).or_default() += 1;
            }
            for (kind, count) in by_kind {
                println!("  {:28} {}", kind, count);
            }
            let with_forms = config
                .objects
                .iter()
                .filter(|o| !o.forms.is_empty())
                .count();
            let forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
            let attrs: usize = config.objects.iter().map(|o| o.attributes.len()).sum();
            let tabular: usize = config.objects.iter().map(|o| o.tabular_sections.len()).sum();
            println!(
                "  objects with forms={} forms={} attributes={} tabular_sections={}",
                with_forms, forms, attrs, tabular
            );
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
    println!("elapsed: {:.1}s", started.elapsed().as_secs_f64());
}
