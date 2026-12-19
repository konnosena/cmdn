# cmdn Symbols

`symbols.woff2` draws the symbols that CLIs such as Claude Code print (⏵ ⎿ ⏸ ⏺ ✻ ⚠ ✓ …) and that phone monospace fonts lack. `style.css` declares it as `cmdn Symbols`, and `term-view.js` lists it after the monospace fonts, so it only fills their gaps.

- Source: `JuliaMono-Regular.ttf` from JuliaMono v0.63.2, https://github.com/cormullion/juliamono/releases/download/v0.63.2/JuliaMono-ttf.zip (sha256 of the .ttf: `40a07da0d1601215eb6b89312eb44128a3e2f36675d3e1f518264bd391fc7023`). Every glyph is one terminal cell wide.
- License: SIL Open Font License 1.1, in `symbols-license.txt` (the release's `LICENSE`). JuliaMono is a Reserved Font Name, so the subset is renamed.
- Ranges, the same as the `unicode-range` in `style.css`: U+2190-21FF Arrows, U+2300-23FF Miscellaneous Technical, U+25A0-25FF Geometric Shapes, U+2600-26FF Miscellaneous Symbols, U+2700-27BF Dingbats, U+2B00-2BFF Miscellaneous Symbols and Arrows.

To regenerate, save the script below as `make_symbols.py` and run it with fontTools 4.69.1 and brotli (`pip install fonttools brotli`):

```
python make_symbols.py JuliaMono-Regular.ttf symbols.woff2
```

```python
import sys
from fontTools import subset
from fontTools.ttLib import TTFont

source, output = sys.argv[1], sys.argv[2]
ranges = 'U+2190-21FF,U+2300-23FF,U+25A0-25FF,U+2600-26FF,U+2700-27BF,U+2B00-2BFF'
subset.main([source, f'--unicodes={ranges}', '--flavor=woff2', '--no-hinting',
             '--layout-features=', '--name-IDs=0,1,2,3,4,5,6,13,14', f'--output-file={output}'])
# JuliaMono is a Reserved Font Name, so the subset needs a name of its own.
font = TTFont(output, recalcTimestamp=False)
names = {1: 'cmdn Symbols', 3: 'cmdn Symbols Regular', 4: 'cmdn Symbols Regular', 6: 'cmdnSymbols-Regular'}
for record in font['name'].names:
    if record.nameID in names:
        record.string = names[record.nameID]
font.save(output)
```

The output is byte-for-byte reproducible (sha256 `48562537bfb581c32a4a5b940c9abc6a4e3e2244ffc985898c0ab3c64d8b4921`, 78,748 bytes).
