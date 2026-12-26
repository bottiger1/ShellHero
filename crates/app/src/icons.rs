//! The icons built into the program: the component library's own and a few more.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString, assets::Assets};

gpui_kit::assets::icon_assets!(Extra, [
    Bookmark, Cable, Check, Columns3, Download, FingerprintPattern, FolderPlus, GripVertical, KeyRound, Link, Lock, Pencil, Server, ShieldCheck, Trash, Unlink,
    Upload, Zap,
]);

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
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
