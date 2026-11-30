# Bundled fonts

Noto Sans is the shared font for the application UI, learning content, and IPA.
Both variable font files include weights 100 through 900, Vietnamese characters,
and IPA symbols. They are bundled locally so font rendering does not depend on a
network connection. Actual code and keyboard shortcuts retain the system
monospace stack. Charis SIL remains a fallback for uncommon phonetic glyphs.

Source: https://github.com/google/fonts/tree/main/ofl/notosans

- `NotoSans-Variable.ttf`: upstream `NotoSans[wdth,wght].ttf`
- `NotoSans-Italic-Variable.ttf`: upstream `NotoSans-Italic[wdth,wght].ttf`
- License: `NotoSans-OFL.txt` (SIL Open Font License 1.1)

The standalone HTML export templates use a system sans-serif stack because they
must work outside the application without access to bundled assets.

## Additional interface fonts

The refreshed interface also bundles Be Vietnam Pro (Regular, Medium, SemiBold,
and Bold) and Literata (regular and italic variable fonts). Their font files
remain local for offline rendering.

- Be Vietnam Pro source: https://github.com/google/fonts/tree/main/ofl/bevietnampro
- Be Vietnam Pro license: `BeVietnamPro-OFL.txt` (SIL Open Font License 1.1)
- Literata source: https://github.com/google/fonts/tree/main/ofl/literata
- Literata license: `Literata-OFL.txt` (SIL Open Font License 1.1)

## Chinese text

Noto Sans SC (Simplified Chinese) renders Chinese characters in transcripts and
the Chinese learning mode. It comes from the npm package
`@fontsource-variable/noto-sans-sc` (pinned in `package.json`), imported in
`src/renderer.ts`: 101 woff2 slices split by unicode-range, about 4.5 MB in all,
bundled into the app so they load offline. The browser fetches only the slices a
page uses. Every font stack in `tailwind.config.js` lists it after the Latin and
Thai fonts, so it only draws the characters they lack.

- Source: https://fontsource.org/fonts/noto-sans-sc
- License: `NotoSansSC-OFL.txt` (SIL Open Font License 1.1)
