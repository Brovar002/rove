use super::{
    Peek,
    load::{self, Preview},
};
use crate::{
    archive::{Archive, Extraction},
    files::{self, FileEntry},
};
use std::{fs, os::unix::fs::symlink, path::Path, sync::atomic::AtomicBool};
static GO: AtomicBool = AtomicBool::new(false);
fn row(path: &Path) -> FileEntry {
    files::read_directory(path.parent().unwrap(), true)
        .unwrap()
        .into_iter()
        .find(|e| e.path == path)
        .unwrap()
}

#[test]
fn the_same_name_in_another_tab_or_listing_never_adopts_an_old_result() {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("file");
    fs::write(&path, "actual").unwrap();
    let selected = row(&path);
    let mut peek = Peek {
        on: true,
        selected: Some(selected.clone()),
        owner: Some((7, 3, false)),
        ..Default::default()
    };
    assert!(peek.matches((7, 3, false), Some(&selected)));
    for owner in [(8, 3, false), (7, 4, false), (7, 3, true)] {
        assert!(!peek.matches(owner, Some(&selected)));
    }
    peek.invalidate();
    assert!(!peek.matches((7, 3, false), Some(&selected)));
}

#[test]
fn selection_rejects_replaced_files_links_and_cancelled_tasks() {
    let tmp = Extraction::new().unwrap();
    let path = tmp.root().join("input");
    fs::write(&path, b"first").unwrap();
    let item = row(&path);
    assert!(load::read(&item, None, false, None, &AtomicBool::new(true)).is_err());
    let saved = tmp.root().join("original");
    fs::rename(&path, &saved).unwrap();
    fs::write(&path, b"other").unwrap();
    assert!(load::read(&item, None, false, None, &GO).is_err());
    fs::remove_file(&path).unwrap();
    symlink(&saved, &path).unwrap();
    assert!(load::read(&item, None, false, None, &GO).is_err());
    assert!(load::read(&row(&path), None, false, None, &GO).is_err());
    assert_eq!(fs::read(saved).unwrap(), b"first");
}

#[test]
fn folders_are_sorted_pruned_and_bounded() {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("folder");
    fs::create_dir_all(path.join("sub")).unwrap();
    fs::write(path.join("data.txt"), b"test").unwrap();
    fs::write(path.join(".hidden"), b"hidden").unwrap();
    let inspect = |hidden| match load::read(&row(&path), None, hidden, None, &GO).unwrap() {
        Preview::Listing(list) => list,
        _ => panic!(),
    };
    let list = inspect(false);
    assert_eq!(list.rows.len(), 2);
    assert!(list.rows[0].is_dir);
    assert_eq!(list.rows[1].size, 4);
    assert_eq!(inspect(true).rows.len(), 3);
    for i in 0..140 {
        fs::write(path.join(i.to_string()), b"").unwrap();
    }
    let list = inspect(false);
    assert!(list.more);
    assert_eq!(list.rows.len(), 128);
}

#[test]
fn images_documents_and_search_matches_use_bounded_pages() {
    let temp = Extraction::new().unwrap();
    let photo = temp.root().join("small.PNG");
    image::RgbaImage::from_pixel(21, 8, image::Rgba([1, 2, 3, 200]))
        .save(&photo)
        .unwrap();
    let Preview::Page(page, false) = load::read(&row(&photo), None, false, None, &GO).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.summary(), "21 × 8");
    assert_eq!(page.pixels().len(), 21 * 8 * 4);
    assert_eq!(&page.pixels()[..4], &[3, 2, 1, 200]);
    let log = temp.root().join("log.txt");
    let mut bytes = vec![b'a'; 70_000];
    bytes.extend_from_slice(b"\nhit");
    fs::write(&log, &bytes).unwrap();
    let Preview::Page(page, false) =
        load::read(&row(&log), None, false, Some(70_001..70_004), &GO).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.summary(), "UTF-8");
    assert!(page.has_mark());
    fs::write(&photo, b"not an image").unwrap();
    assert!(load::read(&row(&photo), None, false, None, &GO).is_err());
    fs::File::create(&photo)
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    assert!(load::read(&row(&photo), None, false, None, &GO).is_err());
}

#[test]
fn exif_portrait_orientation_rotates_pixels_and_dimensions() {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("portrait.jpg");
    let frame = image::RgbImage::from_fn(24, 12, |x, _| {
        if x < 12 {
            image::Rgb([255, 0, 0])
        } else {
            image::Rgb([0, 0, 255])
        }
    });
    frame.save(&path).unwrap();
    let mut jpeg = fs::read(&path).unwrap();
    // JPEG APP1 with a little-endian TIFF IFD carrying Orientation=6.
    let exif = [
        0xff, 0xe1, 0, 34, b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12,
        1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    jpeg.splice(2..2, exif);
    fs::write(&path, jpeg).unwrap();
    let Preview::Page(page, false) = load::read(&row(&path), None, false, None, &GO).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.summary(), "12 × 24");
    let (pixels, _) = page.pixels().as_chunks::<4>();
    // A red left half becomes a red top half after clockwise rotation.
    assert!(pixels[6][2] > 200 && pixels[6][0] < 60);
    assert!(pixels[23 * 12 + 6][0] > 200 && pixels[23 * 12 + 6][2] < 60);
}

#[test]
fn archive_members_use_their_index_and_never_resolve_as_local_files() {
    let temp = Extraction::new().unwrap();
    let root = temp.root();
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder/report.txt"), b"hello").unwrap();
    fs::write(root.join(".gitignore"), b"hidden").unwrap();
    let zip = root.join("sample.zip");
    assert!(
        std::process::Command::new("/usr/bin/zip")
            .env_clear()
            .current_dir(root)
            .args(["-q", "sample.zip", "folder/report.txt", ".gitignore"])
            .status()
            .unwrap()
            .success()
    );
    let Preview::Listing(list) = load::read(&row(&zip), None, false, None, &GO).unwrap() else {
        panic!()
    };
    assert!(list.packed && list.rows.len() == 1 && list.rows[0].is_dir);
    let index = Archive::open(&zip, &GO).unwrap();
    let Preview::Listing(folder) =
        load::read(&list.rows[0], Some(&index), false, None, &GO).unwrap()
    else {
        panic!()
    };
    assert_eq!(folder.rows[0].name, "report.txt");
    assert!(load::read(&folder.rows[0], None, false, None, &GO).is_err());
    let Preview::Page(page, false) =
        load::read(&folder.rows[0], Some(&index), false, None, &GO).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.summary(), "UTF-8");
    fs::write(zip, b"changed").unwrap();
    assert!(load::read(&folder.rows[0], Some(&index), false, None, &GO).is_err());
}
