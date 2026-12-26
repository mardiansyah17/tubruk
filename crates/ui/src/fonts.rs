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
    "Anonymous Pro": "anonymous-pro/AnonymousPro-Regular.ttf", "anonymous-pro/AnonymousPro-Bold.ttf",
        "anonymous-pro/AnonymousPro-Italic.ttf", "anonymous-pro/AnonymousPro-BoldItalic.ttf";
    "Cascadia Code": "cascadia-code/CascadiaCode-Regular.ttf", "cascadia-code/CascadiaCode-Bold.ttf",
        "cascadia-code/CascadiaCode-Italic.ttf", "cascadia-code/CascadiaCode-BoldItalic.ttf";
    "Courier Prime": "courier-prime/CourierPrime-Regular.ttf", "courier-prime/CourierPrime-Bold.ttf",
        "courier-prime/CourierPrime-Italic.ttf", "courier-prime/CourierPrime-BoldItalic.ttf";
    // Fira Code and Inconsolata have no italics; the OS slants the upright styles.
    "Fira Code": "fira-code/FiraCode-Regular.ttf", "fira-code/FiraCode-Bold.ttf";
    "Geist Mono": "geist-mono/GeistMono-Regular.ttf", "geist-mono/GeistMono-Bold.ttf",
        "geist-mono/GeistMono-Italic.ttf", "geist-mono/GeistMono-BoldItalic.ttf";
    "IBM Plex Mono": "ibm-plex-mono/IBMPlexMono-Regular.ttf", "ibm-plex-mono/IBMPlexMono-Bold.ttf",
        "ibm-plex-mono/IBMPlexMono-Italic.ttf", "ibm-plex-mono/IBMPlexMono-BoldItalic.ttf";
    "Inconsolata": "inconsolata/Inconsolata-Regular.ttf", "inconsolata/Inconsolata-Bold.ttf";
    "JetBrains Mono": "jetbrains-mono/JetBrainsMono-Regular.ttf", "jetbrains-mono/JetBrainsMono-Bold.ttf",
        "jetbrains-mono/JetBrainsMono-Italic.ttf", "jetbrains-mono/JetBrainsMono-BoldItalic.ttf";
    "Maple Mono": "maple-mono/MapleMono-Regular.ttf", "maple-mono/MapleMono-Bold.ttf",
        "maple-mono/MapleMono-Italic.ttf", "maple-mono/MapleMono-BoldItalic.ttf";
    "Roboto Mono": "roboto-mono/RobotoMono-Regular.ttf", "roboto-mono/RobotoMono-Bold.ttf",
        "roboto-mono/RobotoMono-Italic.ttf", "roboto-mono/RobotoMono-BoldItalic.ttf";
    "Source Code Pro": "source-code-pro/SourceCodePro-Regular.ttf", "source-code-pro/SourceCodePro-Bold.ttf",
        "source-code-pro/SourceCodePro-It.ttf", "source-code-pro/SourceCodePro-BoldIt.ttf";
    "Space Mono": "space-mono/SpaceMono-Regular.ttf", "space-mono/SpaceMono-Bold.ttf",
        "space-mono/SpaceMono-Italic.ttf", "space-mono/SpaceMono-BoldItalic.ttf";
    "Victor Mono": "victor-mono/VictorMono-Regular.ttf", "victor-mono/VictorMono-Bold.ttf",
        "victor-mono/VictorMono-Italic.ttf", "victor-mono/VictorMono-BoldItalic.ttf";
}

/// Names of the bundled families in alphabetical order, for the Settings UI.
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
