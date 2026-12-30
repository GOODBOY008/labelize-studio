//! Small outline glyphs for the native tools missing from the component icon set.
use gpui::{AssetSource, SharedString};
use gpui_component::IconNamed;
use std::borrow::Cow;

pub struct Assets;

macro_rules! glyphs {
    ($($name:ident => $path:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub enum Glyph { $($name),+ }

        impl IconNamed for Glyph {
            fn path(self) -> SharedString {
                match self { $(Self::$name => concat!("studio/", stringify!($name), ".svg").into()),+ }
            }
        }

        const GLYPHS: &[(&str, &[u8])] = &[
            $((concat!("studio/", stringify!($name), ".svg"),
               concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
                   $path, r#""/></svg>"#).as_bytes())),+
        ];
    };
}

glyphs! {
    Design => "M3 6l3-3 15 15-3 3L3 6M5 16l3-3M11 16l-4 4-4 1 1-4 1-1M14 8l4-4 2 2-4 4M6 9l2-2m3 7 2-2",
    Document => "M5 3h9l5 5v13H5zM14 3v6h5M9 13h6m-6 4h6",
    Code => "M8 6l-6 6 6 6M16 6l6 6-6 6",
    Fit => "M3 9V5h5m8 0h5v4M3 15v4h5m8 0h5v-4M8 9h8v6H8z",
    Jobs => "M9 5H5v16h14V5h-4M9 3h6v4H9zM9 11h6m-6 4h6",
    History => "M3 5v5h5M3.5 10a9 9 0 1 1 1.2 7M12 7v5l3 2",
    Printer => "M6 9V3h12v6M6 18H3V9h18v9h-3M6 15h12v6H6zM17 12h1",
    Engine => "M5 5h14v14H5zM9 9h6v6H9zM9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3",
    Save => "M3 3h14l4 4v14H3zM8 3v6h8V3M7 21v-7h10v7",
    Text => "M5 7V4h14v3M12 4v16m-4 0h8",
    Rectangle => "M3 5h18v14H3z",
    Ellipse => "M21 12a9 8 0 1 1-18 0a9 8 0 1 1 18 0",
    Line => "M3 19 21 5",
    Image => "M3 4h18v16H3zM3 17l5-5 3 3 5-6 5 6M9 8a1 1 0 1 1-2 0a1 1 0 1 1 2 0",
    Barcode => "M3 5v14M6 5v11M10 5v11M13 5v11M15 5v11M18 5v11M21 5v14M8 19h8",
    Qr => "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h4M21 13v1M14 21v-2M18 21h3",
    Locked => "M5 10h14v11H5zM8 10V7a4 4 0 1 1 8 0v3M12 14v3",
    Unlocked => "M5 10h14v11H5zM8 10V7a4 4 0 1 1 8 0M12 14v3",
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, svg)) = GLYPHS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(svg)));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut names = gpui_component_assets::Assets.list(path)?;
        names.extend(
            GLYPHS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        Ok(names)
    }
}
