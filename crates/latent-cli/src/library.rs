//! Scripting commands emit one JSON value per line.
use super::{resolve_photo, Args, SortOrder};
use serde_json::json;

const SORTS: &[(&str, SortOrder)] = &[
    ("capture-desc", SortOrder::CaptureDateDesc),
    ("capture-asc", SortOrder::CaptureDateAsc),
    ("name", SortOrder::FileNameAsc),
    ("import", SortOrder::ImportOrderAsc),
    ("camera", SortOrder::CameraAsc),
    ("rating-desc", SortOrder::RatingDesc),
    ("rating-asc", SortOrder::RatingAsc),
    ("label", SortOrder::ColorLabelAsc),
];

pub(super) fn sort(name: &str) -> Result<SortOrder, String> {
    SORTS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, order)| *order)
        .ok_or_else(|| format!("unknown sort order {name}"))
}

pub(super) fn collections(args: &Args) -> Result<(), String> {
    let mut lib = args.open_library()?;
    let action = args.positional.get(1).map(String::as_str).unwrap_or("list");
    let filter = args
        .flag(&["filter"])
        .map(serde_json::from_str::<latent_catalog::PhotoFilter>)
        .transpose()
        .map_err(|e| format!("invalid filter: {e}"))?;
    let order = args.flag(&["sort"]).map(sort).transpose()?;
    match action {
        "list" => {
            for c in lib.collections().map_err(|e| e.to_string())? {
                println!(
                    "{}",
                    json!({"id": c.id, "name": c.name, "filter": c.filter, "sort": SORTS.iter().find(|(_, order)| *order == c.sort).map(|(key, _)| key)})
                );
            }
        }
        "create" => {
            let id = lib
                .create_collection(
                    &args.positional(2)?,
                    &filter.unwrap_or_default(),
                    order.unwrap_or_default(),
                )
                .map_err(|e| e.to_string())?;
            println!("{}", json!({"id":id}));
        }
        "show" | "update" | "delete" => {
            let id: i64 = args
                .positional(2)?
                .parse()
                .map_err(|_| "expected collection ID")?;
            let c = lib
                .collections()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|c| c.id == id)
                .ok_or_else(|| format!("no collection with ID {id}"))?;
            match action {
                "show" => {
                    for p in lib.collection_photos(&c).map_err(|e| e.to_string())? {
                        println!(
                            "{}",
                            json!({"id":p.photo_id.to_hex(), "path":p.path,"online":p.online})
                        );
                    }
                }
                "update" => lib
                    .update_collection(
                        id,
                        args.flag(&["name"]).unwrap_or(&c.name),
                        filter.as_ref().unwrap_or(&c.filter),
                        order.unwrap_or(c.sort),
                    )
                    .map_err(|e| e.to_string())?,
                _ => lib.delete_collection(id).map_err(|e| e.to_string())?,
            }
        }
        _ => return Err("expected collections list, create, show, update or delete".into()),
    }
    Ok(())
}

pub(super) fn duplicates(args: &Args) -> Result<(), String> {
    let mut lib = args.open_library()?;
    if let Some(keeper) = args.flag(&["keep"]) {
        let id = resolve_photo(&lib, keeper)?.photo_id;
        lib.choose_keeper(&id).map_err(|e| e.to_string())?;
    } else if args.boolean(&["keep"]) {
        return Err("--keep requires a photo ID or path".into());
    }
    for group in lib.find_duplicates().map_err(|e| e.to_string())? {
        let mut copies = vec![];
        for id in group {
            let p = lib
                .catalog()
                .photo(&id)
                .map_err(|e| e.to_string())?
                .ok_or("missing duplicate")?;
            let keeper = lib.catalog().is_keeper(&id).map_err(|e| e.to_string())?;
            copies.push(json!({"id":id.to_hex(),"path":p.file_path,"keeper":keeper,"online":p.file_path.is_file()}));
        }
        println!("{}", json!(copies));
    }
    Ok(())
}

pub(super) fn relink(args: &Args) -> Result<(), String> {
    let mut lib = args.open_library()?;
    if args.boolean(&["missing"]) {
        lib.refresh_availability().map_err(|e| e.to_string())?;
        for p in lib
            .catalog()
            .photos(SortOrder::FileNameAsc)
            .map_err(|e| e.to_string())?
        {
            if !p.online {
                println!("{}", json!({"id":p.photo_id.to_hex(),"path":p.file_path}));
            }
        }
        return Ok(());
    }
    let id = resolve_photo(&lib, &args.positional(1)?)?.photo_id;
    lib.relink_photo(&id, std::path::Path::new(&args.positional(2)?))
        .map_err(|e| e.to_string())?;
    let p = lib
        .catalog()
        .photo(&id)
        .map_err(|e| e.to_string())?
        .ok_or("missing photo")?;
    println!(
        "{}",
        json!({"id":id.to_hex(),"path":p.file_path,"name":p.file_name,"online":p.online,"size":p.file_size,"mtime":p.file_mtime_unix})
    );
    Ok(())
}
