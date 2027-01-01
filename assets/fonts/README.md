# Bundled fonts (browser build)

A web page can't use the system's fonts, so the browser build embeds these
(see `web_fonts` in `src/main.rs`). All are under the SIL Open Font License.

- `InterVariable.ttf`: Inter 4 (https://github.com/rsms/inter), the UI and chat
  font. It's modified in one way: the name table has a second family-name
  record (English, UK) reading "IBM Plex Sans". gpui's web text system resolves
  its system UI font (`.SystemUIFont`) to that name, and anything drawn without
  an explicit font, such as a view gpui draws outside the window's tree, asks
  for it. Without the alias, such text panics the app. Inter has no Reserved
  Font Name, so a modified copy may keep its name. To redo it:
  `fontTools`: `TTFont(p)["name"].setName("IBM Plex Sans", 1, 3, 1, 0x809)`.
- `FiraMono-Medium.ttf`: Fira Mono, the monospace font, unmodified ("Fira" is
  a Reserved Font Name, so it can't be changed under that name).
- `NotoSansArabic-Regular.ttf` and `NotoSansDevanagari-Regular.ttf`: Noto Sans (https://github.com/notofonts), for Arabic and Hindi. Cut from Google Fonts' variable fonts to one weight and width: `fontTools.varLib.instancer.instantiateVariableFont(font, {"wdth": 100, "wght": 400})`.
