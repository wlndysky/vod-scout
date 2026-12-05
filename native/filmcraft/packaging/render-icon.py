"""Derive stable native application icons from the approved root artwork."""
import base64
import io
import sys
from pathlib import Path

from PIL import Image

source, directory = map(Path, sys.argv[1:])
image = Image.open(source).convert('RGBA')
resample = Image.Resampling.LANCZOS

def png(size):
    return image.resize((size, size), resample)

def save_png(path, size):
    path.parent.mkdir(parents=True, exist_ok=True)
    png(size).save(path, format='PNG')

save_png(directory / 'filmcraft-1024.png', 1024)
for size in (16, 24, 32, 48, 64, 128, 256, 512):
    save_png(directory / 'hicolor' / f'{size}x{size}' / 'apps' / 'ai.storyteller.filmcraft.png', size)

# Preserve the authored tile and add only the transparent macOS Dock margin.
mac = Image.new('RGBA', (1024, 1024))
mac.alpha_composite(png(824), (100, 100))
mac.resize((512, 512), resample).save(directory / 'filmcraft-macos-512.png')
mac.save(directory / 'filmcraft.icns', format='ICNS')
image.save(directory / 'filmcraft.ico', format='ICO', sizes=[(s, s) for s in (16, 20, 24, 32, 40, 48, 64, 128, 256)])

# A scalable-theme lookup must not silently select the previous FilmCraft artwork.
buffer = io.BytesIO()
image.save(buffer, format='PNG')
encoded = base64.b64encode(buffer.getvalue()).decode('ascii')
(directory / 'hicolor/scalable/apps/ai.storyteller.filmcraft.svg').write_text(
    '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" '
    'viewBox="0 0 1024 1024"><image width="1024" height="1024" '
    f'xlink:href="data:image/png;base64,{encoded}"/></svg>\n', encoding='utf-8')
