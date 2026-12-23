//! Fonts embedded in the executable (`assets/fonts`, all SIL OFL 1.1), usable in every `*.fontFamily`
//! setting without being installed. Bundled families win over installed ones with the same name.

use std::borrow::Cow;

macro_rules! fonts {
    ($($family:literal: $($file:literal),+;)+) => {
        /// Bundled families with their font files.
        const BUNDLED: &[(&str, &[&[u8]])] = &[$(($family, &[$(include_bytes!(concat!("../assets/fonts/", $file))),+])),+];
    };
}

fonts! {
    "Cascadia Code": "cascadia-code/CascadiaCode-Regular.ttf", "cascadia-code/CascadiaCode-Bold.ttf",
        "cascadia-code/CascadiaCode-Italic.ttf", "cascadia-code/CascadiaCode-BoldItalic.ttf";
    // Fira Code has no italics; the OS slants the upright styles.
    "Fira Code": "fira-code/FiraCode-Regular.ttf", "fira-code/FiraCode-Bold.ttf";
    "Geist Mono": "geist-mono/GeistMono-Regular.ttf", "geist-mono/GeistMono-Bold.ttf",
        "geist-mono/GeistMono-Italic.ttf", "geist-mono/GeistMono-BoldItalic.ttf";
    "JetBrains Mono": "jetbrains-mono/JetBrainsMono-Regular.ttf", "jetbrains-mono/JetBrainsMono-Bold.ttf",
        "jetbrains-mono/JetBrainsMono-Italic.ttf", "jetbrains-mono/JetBrainsMono-BoldItalic.ttf";
}

/// Names of the bundled families, for the Settings UI.
pub fn bundled_families() -> impl Iterator<Item = &'static str> {
    BUNDLED.iter().map(|(family, _)| *family)
}

/// Font files to register with the text system before the first window opens.
pub fn bundled_fonts() -> Vec<Cow<'static, [u8]>> {
    BUNDLED.iter().flat_map(|(_, files)| files.iter().map(|f| Cow::Borrowed(*f))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_carry_their_family_name() {
        for (family, files) in BUNDLED {
            // Font name tables store names as UTF-16BE.
            let name: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for (i, file) in files.iter().enumerate() {
                assert!(file.starts_with(&[0, 1, 0, 0]), "{family} #{i} is a TrueType font");
                assert!(file.windows(name.len()).any(|w| w == name), "{family} #{i}");
            }
        }
    }
}
