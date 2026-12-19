//! Wayland offers one item with alternative MIME types. File URLs stay local.
use super::*;
use crate::content::{self, Provider, ReaderGuard, Translator};
use crate::model::*;
use crate::store::{Batch, BatchId, StoreKind};
use oink_foundation::{DeviceId, clipboard::ClipPlatform};
use std::io::{self, Read};

fn failure(error: io::Error) -> ClipboardError {
    ClipboardError::ContentUnavailable(content::reason(&error))
}

const MARKER: &str = "application/x-oink-clip-id";
// Opaque data is only reconstructed on Linux for explicitly supported inert MIME types.
const EXTRA: &[&str] = &[
    "image/jpeg",
    "image/webp",
    "image/bmp",
    "text/markdown",
    "text/csv",
    "application/json",
];
struct LinuxTranslator;
impl Translator for LinuxTranslator {
    fn standard(&self, rep: &Representation, bytes: &[u8]) -> io::Result<Vec<ClipData>> {
        content::decode_standard(rep, bytes)
    }
}

pub(super) fn capture(
    generation: u64,
    mimes: &[String],
    check: ReaderGuard,
    read: impl Fn(&str) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> Result<crate::CapturedClipboard, ClipboardError> {
    let mut representations = Vec::new();
    let mut reads = HashMap::new();
    let mut roots = Vec::new();
    if let Some(mime) = first_mime(mimes, &["text/uri-list", "x-special/gnome-copied-files"]) {
        check().map_err(|_| ClipboardError::Busy)?;
        let bytes = read(&mime).map_err(failure)?;
        check().map_err(|_| ClipboardError::Busy)?;
        if bytes.len() > INVENTORY_BYTES {
            return Err(ClipboardError::ContentUnavailable(Unavailable::LimitExceeded));
        }
        let text =
            std::str::from_utf8(&bytes).map_err(|_| ClipboardError::ContentUnavailable(Unavailable::InvalidData))?;
        for entry in uri_entries(text) {
            if let Some(path) = entry.local_path {
                roots.push((NodeId(roots.len() as u64 + 1), path));
            }
        }
    }
    let files = if roots.is_empty() {
        None
    } else {
        Some(content::namespace::Local::clipboard(roots).map_err(failure)? as Arc<dyn content::namespace::Namespace>)
    };
    for (standard, aliases) in [
        (
            StandardFormat::Text,
            &[
                "text/plain;charset=utf-8",
                "text/plain; charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "STRING",
            ][..],
        ),
        (StandardFormat::Html, &["text/html;charset=utf-8", "text/html"][..]),
        (StandardFormat::Rtf, &["application/rtf", "text/rtf"][..]),
        (StandardFormat::Png, &["image/png"][..]),
    ] {
        // File managers also advertise absolute paths as plain text.
        if files.is_some() {
            break;
        }
        let Some(mime) = first_mime(mimes, aliases) else {
            continue;
        };
        let id = RepresentationId(representations.len() as u32 + 1);
        reads.insert(id, (mime, Some(standard)));
        representations.push(Representation {
            id,
            standard: Some(standard),
            format: NativeFormat::Unknown(crate::negotiation::portable_format(standard).into()),
            medium: Medium::Bytes,
            aspect: 1,
            index: -1,
            data: RepresentationData::Reader {
                size: ContentSize::Unknown,
            },
        });
    }
    for &mime in EXTRA.iter().chain(std::iter::once(&MARKER)) {
        if files.is_some() && mime != MARKER {
            continue;
        }
        if !mimes.iter().any(|m| m == mime) {
            continue;
        }
        let id = RepresentationId(u32::MAX - representations.len() as u32);
        reads.insert(id, (mime.to_owned(), None));
        representations.push(Representation {
            id,
            standard: None,
            format: NativeFormat::Unknown(format!("linux-mime:{mime}")),
            medium: Medium::Bytes,
            aspect: 1,
            index: -1,
            data: RepresentationData::Reader {
                size: ContentSize::Unknown,
            },
        });
    }
    let roots = files.as_ref().map(|ns| ns.roots()).unwrap_or_default();
    let mut items = Vec::new();
    if !representations.is_empty() {
        items.push(ContentItem {
            id: ItemId(0),
            file: None,
            virtual_files: false,
            representations,
        });
    }
    for root in &roots {
        items.push(ContentItem {
            id: ItemId(root.id.0 as u32),
            file: Some(root.id),
            virtual_files: false,
            representations: vec![Representation {
                id: RepresentationId(root.id.0 as u32),
                format: NativeFormat::Unknown("oink:file-namespace/1".into()),
                standard: None,
                medium: Medium::Bytes,
                aspect: 1,
                index: -1,
                data: RepresentationData::File(root.id),
            }],
        });
    }
    let inventory = Inventory {
        id: OfferId {
            clip: ClipId {
                origin: DeviceId([0; 32]),
                seq: 0,
            },
            generation,
        },
        platform: ClipPlatform::Linux,
        items,
        roots,
    };
    let current = check.clone();
    let native = content::clipboard::Clipboard::new(
        inventory,
        Box::new(move |id| {
            let (mime, standard) = reads
                .get(&id)
                .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))?;
            current()?;
            let result = read(mime);
            current()?;
            let bytes = result?;
            if bytes.len() as u64 > REPRESENTATION_BYTES {
                return Err(content::unavailable(Unavailable::LimitExceeded));
            }
            let bytes = if matches!(standard, Some(StandardFormat::Text | StandardFormat::Html)) {
                decode_text(bytes).replace("\r\n", "\n").into_bytes()
            } else {
                bytes
            };
            Ok(Box::new(io::Cursor::new(bytes)) as crate::FileReader)
        }),
        check.clone(),
        Arc::new(LinuxTranslator),
        files,
    )
    .map_err(failure)?;
    check().map_err(|_| ClipboardError::Busy)?;
    Ok(crate::CapturedClipboard {
        snapshot: ClipSnapshot {
            items: content::items(&native.inventory()),
            sensitivity: Sensitivity::Normal,
            change_count: generation,
        },
        content: Some(native),
    })
}

fn stage_files(spec: &NativeSpec, data: &Path, current: &ReaderGuard) -> io::Result<(Batch, Vec<FileEntry>)> {
    let source = spec
        .file_contents
        .as_ref()
        .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))?;
    let namespace = source.namespace();
    if let Some(ns) = &namespace {
        ns.prepare_while(&|| current().is_ok())?;
    }
    let entries = source.descriptor_entries()?.unwrap_or_else(|| spec.files.clone());
    let nodes = source.descriptor_nodes()?;
    if nodes.as_ref().is_some_and(|nodes| nodes.len() != entries.len()) {
        return Err(content::unavailable(Unavailable::InvalidData));
    }
    if entries.len() > MAX_DISCOVERED_NODES {
        return Err(content::unavailable(Unavailable::LimitExceeded));
    }
    let batch = Batch::create(data, StoreKind::PromiseExport, BatchId::random()?)?;
    let base = batch.path().join("files");
    std::fs::create_dir(&base)?;
    let mut roots = Vec::new();
    for (index, mut entry) in entries.into_iter().enumerate() {
        current()?;
        if entry
            .path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.contains(['\\', '\0']))
        {
            return Err(content::unavailable(Unavailable::InvalidData));
        }
        let path = base.join(&entry.path);
        if entry.is_dir {
            std::fs::create_dir(&path)?;
        } else {
            let mut output = std::fs::File::create_new(&path)?;
            // Remote::native_open requires an OS-specific placeholder binding. Linux
            // instead opens the selected version through the linked namespace.
            let (reader, size) = if let (Some(ns), Some(nodes)) = (&namespace, &nodes) {
                let selected = ns.select(nodes[index].id)?;
                let ContentSize::Known(size) = selected.size else {
                    return Err(content::unavailable(Unavailable::InvalidData));
                };
                current()?;
                (ns.open(selected.id, selected.version, 0)?, Some(size))
            } else {
                let size = source
                    .metadata(index)?
                    .map(|v| v.size)
                    .or_else(|| source.descriptor_size_known(index).then_some(entry.size));
                (source.open(index)?, size)
            };
            let mut reader = content::terminal_reader(content::guarded(reader, current.clone())?);
            let copied = io::copy(
                &mut reader.by_ref().take(size.unwrap_or(u64::MAX).saturating_add(1)),
                &mut output,
            )?;
            if size.is_some_and(|n| n != copied) {
                return Err(content::unavailable(Unavailable::InvalidData));
            }
        }
        if !entry.path.contains('/') {
            entry.local_path = Some(path);
            roots.push(entry);
        }
    }
    if roots.is_empty() {
        return Err(content::unavailable(Unavailable::NoSuchItem));
    }
    batch.complete()?;
    Ok((batch, roots))
}

type Prepared = (HashMap<String, Vec<u8>>, Option<Batch>);
pub(super) fn prepare(
    mut spec: NativeSpec,
    data: Option<&Path>,
    current: ReaderGuard,
) -> Result<Prepared, ClipboardError> {
    current().map_err(|_| ClipboardError::Busy)?;
    spec.prepare_promises_while(&|| current().is_ok()).map_err(failure)?;
    let mut payloads = HashMap::new();
    let batch = if !spec.files.is_empty() {
        let (batch, roots) =
            stage_files(&spec, data.ok_or(ClipboardError::FileProviderUnavailable)?, &current).map_err(failure)?;
        let uri = uri_list(&roots);
        payloads.insert("text/uri-list".into(), uri.as_bytes().to_vec());
        payloads.insert(
            "x-special/gnome-copied-files".into(),
            format!("copy\n{}", uri.replace("\r\n", "\n")).into_bytes(),
        );
        Some(batch)
    } else {
        None
    };
    for item in spec.inventory.items.iter().filter(|item| item.file.is_none()) {
        for rep in &item.representations {
            let mime = match rep.standard {
                Some(StandardFormat::Text) => "text/plain;charset=utf-8",
                Some(StandardFormat::Html) => "text/html",
                Some(StandardFormat::Rtf) => "application/rtf",
                Some(StandardFormat::Png) => "image/png",
                Some(StandardFormat::Url) if batch.is_none() => "text/uri-list",
                None if spec.inventory.platform == ClipPlatform::Linux => {
                    let NativeFormat::Unknown(name) = &rep.format else {
                        continue;
                    };
                    let Some(mime) = name.strip_prefix("linux-mime:").filter(|m| EXTRA.contains(m)) else {
                        continue;
                    };
                    mime
                }
                _ => continue,
            };
            if payloads.contains_key(mime)
                || !matches!(
                    rep.data,
                    RepresentationData::Reader { .. } | RepresentationData::Inline(_)
                )
            {
                continue;
            }
            current().map_err(|_| ClipboardError::Busy)?;
            let reader = spec.contents.open(rep.id).map_err(failure)?;
            let mut reader = content::terminal_reader(content::guarded(reader, current.clone()).map_err(failure)?);
            let mut bytes = content::read_all(&mut reader).map_err(failure)?;
            if rep.standard == Some(StandardFormat::Url) {
                let link = content::url::Link::decode(&bytes).map_err(failure)?;
                if !link.url.starts_with("https://") && !link.url.starts_with("http://") {
                    continue;
                }
                bytes = format!("{}\r\n", link.url).into_bytes();
            }
            payloads.insert(mime.to_string(), bytes);
        }
    }
    current().map_err(|_| ClipboardError::Busy)?;
    if payloads.is_empty() {
        return Err(ClipboardError::ContentUnavailable(Unavailable::Unsupported));
    }
    if let Some(marker) = crate::dedupe::marker(spec.inventory.id) {
        payloads.insert(MARKER.to_string(), marker);
    }
    Ok((payloads, batch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed() -> ReaderGuard {
        Arc::new(|| Ok(()))
    }

    fn spec(contents: Arc<dyn Provider>) -> NativeSpec {
        NativeSpec {
            inventory: contents.inventory(),
            contents,
            files: Vec::new(),
            file_contents: None,
            sensitivity: Sensitivity::Normal,
        }
    }

    #[test]
    fn lazy_offer_roundtrips_portable_formats_and_expires() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let live = Arc::new(AtomicBool::new(true));
        let valid = live.clone();
        let captured = capture(
            17,
            &[
                "text/plain".into(),
                "UTF8_STRING".into(),
                "text/html".into(),
                "application/private".into(),
            ],
            Arc::new(move || {
                if valid.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err(content::clipboard::changed())
                }
            }),
            move |mime| {
                log.lock().unwrap().push(mime.to_owned());
                Ok(match mime {
                    "UTF8_STRING" => b"hello\r\n".to_vec(),
                    "text/html" => b"<b>hello</b>".to_vec(),
                    _ => panic!(),
                })
            },
        )
        .unwrap();
        assert!(calls.lock().unwrap().is_empty());
        let provider = captured.content.unwrap();
        let inv = provider.inventory();
        assert_eq!(inv.platform, ClipPlatform::Linux);
        assert_eq!(inv.items[0].representations.len(), 2);
        let (payloads, _) = prepare(spec(provider.clone()), None, allowed()).unwrap();
        assert_eq!(payloads["text/plain;charset=utf-8"], b"hello\n");
        assert_eq!(payloads["text/html"], b"<b>hello</b>");
        live.store(false, Ordering::Release);
        assert!(provider.open(RepresentationId(1)).is_err());
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn file_offer_stages_a_tree_without_exporting_source_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("a folder");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("中文.txt"), b"portable").unwrap();
        let selection = format!("copy\nfile://{}\n", percent_encode(root.to_str().unwrap()));
        let captured = capture(
            3,
            &["x-special/gnome-copied-files".into(), "text/plain".into()],
            allowed(),
            move |mime| {
                assert_eq!(mime, "x-special/gnome-copied-files");
                Ok(selection.clone().into_bytes())
            },
        )
        .unwrap();
        let mut spec = spec(captured.content.unwrap());
        assert_eq!(spec.inventory.roots.len(), 1);
        assert!(spec.inventory.items.iter().all(|item| item.file.is_some()));
        let files = content::namespace::Files::new(
            spec.contents.namespace().unwrap(),
            crate::sync::files::TargetOs::current(),
        )
        .unwrap();
        spec.files = files.roots().to_vec();
        spec.file_contents = Some(files);
        let (payloads, batch) = prepare(spec, Some(temp.path()), allowed()).unwrap();
        let batch = batch.unwrap();
        let urls = std::str::from_utf8(&payloads["text/uri-list"]).unwrap();
        let entries = uri_entries(urls);
        assert_eq!(entries.len(), 1);
        let dest = entries[0].local_path.as_ref().unwrap();
        assert!(dest.starts_with(batch.path()));
        assert_eq!(std::fs::read(dest.join("中文.txt")).unwrap(), b"portable");
    }

    #[test]
    fn cancellation_precedes_render_and_commit() {
        let captured = capture(5, &["text/plain".into()], allowed(), |_| panic!()).unwrap();
        let result = backend().unwrap().write_native_cancellable(
            spec(captured.content.unwrap()),
            Arc::new(|| panic!()),
            Arc::new(|| Err(content::clipboard::changed())),
        );
        assert!(matches!(result, Err(ClipboardError::Busy)));
    }

    #[test]
    fn only_local_absolute_file_urls_are_accepted() {
        let files = uri_entries("file://server/share\nfile:///tmp/%2e%2e/etc\nfile:///\nfile://localhost/tmp/a%20b\n");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].local_path.as_deref(), Some(Path::new("/tmp/a b")));
    }
}
