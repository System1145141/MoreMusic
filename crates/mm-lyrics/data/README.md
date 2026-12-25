# Bundled OpenCC reverse-variant dictionaries

Source: [BYVoid/OpenCC](https://github.com/BYVoid/OpenCC/tree/8cf737a4e193db27d675b2ce9867d84aace33745/data/dictionary),
revision `8cf737a4e193db27d675b2ce9867d84aace33745`.

- `TWVariantsRev.txt` is generated from upstream `TWVariants.txt` using the ordering and
  `@reverse-prefer` rules in upstream `data/scripts/common.py:reverse_items` (called by
  `reverse.py`).
- `TWVariantsRevPhrases.txt` is copied unchanged from that revision. Phrase exceptions preserve
  distinctions such as 才華, 著作 and the surname 梁 while converting 橋梁 to 橋樑.

These dictionaries are licensed under Apache-2.0; see [OpenCC-LICENSE.txt](OpenCC-LICENSE.txt).
They are embedded into `mm-lyrics` and override the `TWVariantsRev` / `TWVariantsRevPhrases`
slots of the bundled `opencc-fmmseg` dictionary to implement the `traditional-variants`
(异体繁体) profile: `s2t` followed by the reverse-variant `tw2t` stage.
