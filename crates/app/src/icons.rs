//! The pictures built into the program: our own coloured ones, those of the Material Icon Theme for
//! files, and the plain ones of the component library for small controls.

use std::{borrow::Cow, collections::HashMap, sync::LazyLock};

use gpui_kit::{AssetSource, Div, Result, SharedString, assets::Assets, component::button::Button, div, img, prelude::*};

gpui_kit::assets::icon_assets!(Extra, [GripVertical]);

macro_rules! art {
    ($($name:ident $file:literal,)*) => {
        /// A picture drawn for this program.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum Art { $($name),* }

        impl Art {
            fn path(self) -> &'static str {
                match self { $(Art::$name => concat!("art/", $file)),* }
            }
        }

        fn art(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("art/", $file) => Some(include_bytes!(concat!("../assets/art/", $file, ".svg"))),)*
                _ => None,
            }
        }
    };
}

art! {
    About "about",
    // The program itself. Windows gets it from `assets/icon.ico`.
    App "app",
    Bookmark "bookmark",
    BrokenLink "broken-link",
    Delete "delete",
    Done "done",
    Download "download",
    Edit "edit",
    File "file",
    Folder "folder",
    FolderOpen "folder-open",
    HostKey "host-key",
    Key "key",
    Link "link",
    Lock "lock",
    New "new",
    Quick "quick",
    Refresh "refresh",
    Search "search",
    Secure "secure",
    Server "server",
    Settings "settings",
    Tunnels "tunnels",
    Upload "upload",
}

impl Art {
    pub fn draw(self) -> Div {
        picture(self.path())
    }

    /// Without colour, for something that is off.
    pub fn draw_gray(self) -> Div {
        frame().opacity(0.6).child(img(self.path()).size_full().grayscale(true))
    }
}

fn frame() -> Div {
    div().flex_none().size_4()
}

fn picture(path: impl Into<SharedString>) -> Div {
    frame().child(img(path.into()).size_full())
}

/// Buttons take only pictures of one colour as their icon.
pub trait ArtButton: Sized {
    /// A button that is just a picture. Its tooltip is its name.
    fn art(self, art: Div, enabled: bool) -> Self;
    fn art_label(self, art: Art, label: impl Into<SharedString>, enabled: bool) -> Self;
}

impl ArtButton for Button {
    fn art(self, art: Div, enabled: bool) -> Self {
        self.px_0p5().child(art.when(!enabled, |art| art.opacity(0.4)))
    }

    fn art_label(self, art: Art, label: impl Into<SharedString>, enabled: bool) -> Self {
        let label = label.into();
        self.accessibility_label(label.clone())
            .child(art.draw().when(!enabled, |art| art.opacity(0.4)))
            .child(div().min_w_0().whitespace_nowrap().text_ellipsis().child(label))
    }
}

/// Made by `scripts/file-icons.mjs` from the Material Icon Theme. Each line is a kind, a name and
/// a value: the picture of an "icon", or the icon of a file "name", an "ext" or a "folder".
static TABLE: &str = include_str!("../assets/file-icons.txt");

#[derive(Default)]
struct FileIcons {
    pictures: HashMap<&'static str, &'static str>,
    names: HashMap<&'static str, &'static str>,
    extensions: HashMap<&'static str, &'static str>,
    folders: HashMap<&'static str, &'static str>,
}

static FILE_ICONS: LazyLock<FileIcons> = LazyLock::new(|| {
    let mut all = FileIcons::default();
    for line in TABLE.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(name), Some(value)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let map = match kind {
            "icon" => &mut all.pictures,
            "name" => &mut all.names,
            "ext" => &mut all.extensions,
            _ => &mut all.folders,
        };
        map.insert(name, value);
    }
    all
});

/// The icon for a file or folder, if its name or ending is a known one.
fn icon_for(name: &str, folder: bool) -> Option<&'static str> {
    let (all, name) = (&*FILE_ICONS, name.to_lowercase());
    if folder {
        let bare = name.strip_prefix("__").and_then(|n| n.strip_suffix("__"));
        let bare = bare.unwrap_or_else(|| name.strip_prefix(['.', '_', '-']).unwrap_or(&name));
        return all.folders.get(bare).copied();
    }
    // The longest ending first, such as "d.ts" before "ts".
    let endings = name.match_indices('.').map(|(i, _)| &name[i + 1..]);
    all.names.get(name.as_str()).or_else(|| endings.into_iter().find_map(|e| all.extensions.get(e))).copied()
}

/// The picture of a file or folder in a list.
pub fn file_picture(name: &str, folder: bool, dark: bool) -> Div {
    let Some(icon) = icon_for(name, folder) else {
        return if folder { Art::Folder } else { Art::File }.draw();
    };
    // Some have another version for light backgrounds.
    let light = (!dark).then(|| format!("{icon}_light")).filter(|l| FILE_ICONS.pictures.contains_key(l.as_str()));
    picture(format!("file/{}", light.as_deref().unwrap_or(icon)))
}

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(picture) = art(path) {
            return Ok(Some(Cow::Borrowed(picture)));
        }
        if let Some(name) = path.strip_prefix("file/") {
            return Ok(FILE_ICONS.pictures.get(name).map(|svg| Cow::Borrowed(svg.as_bytes())));
        }
        // The library's source reports a missing icon as an error, so it goes last.
        match Extra.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = Assets.list(path)?;
        all.extend(Extra.list(path)?);
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_get_the_icon_of_their_name_or_ending() {
        assert_eq!(icon_for("run.py", false), Some("python"));
        assert_eq!(icon_for("RUN.PY", false), Some("python"));
        assert_eq!(icon_for("Dockerfile", false), Some("docker"));
        assert_eq!(icon_for("types.d.ts", false), Some("typescript-def"));
        assert_eq!(icon_for("old.backup.py", false), Some("python"));
        assert_eq!(icon_for("web.service", false), Some("systemd"));
        assert_eq!(icon_for("something", false), None);
        assert_eq!(icon_for("", false), None);
    }

    #[test]
    fn folders_do_not_get_the_icon_of_a_file() {
        assert_eq!(icon_for("src", true), Some("folder-src"));
        assert_eq!(icon_for(".git", true), Some("folder-git"));
        assert_eq!(icon_for("__tests__", true), Some("folder-test"));
        assert_eq!(icon_for("backup.py", true), None);
    }

    #[test]
    fn every_icon_has_a_picture() {
        let all = &*FILE_ICONS;
        for (name, icon) in all.names.iter().chain(&all.extensions).chain(&all.folders) {
            assert!(all.pictures.contains_key(icon), "{name}: {icon}");
        }
        assert!(all.pictures.values().all(|svg| svg.starts_with("<svg ") && svg.ends_with("</svg>")));
        assert!(Icons.load("file/python").unwrap().is_some());
        assert!(Icons.load(Art::Folder.path()).unwrap().is_some());
    }
}
