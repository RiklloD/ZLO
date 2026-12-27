# Pictures, models, sounds

`action=art` first: palettes, proportions, lighting, typography, animation, sound, and what to avoid. Whatever you make has to fit it. `art_set art={…}` changes parts of it; ask before you change what the person approved.

`action=assets` lists every file with its size, texture memory, triangles, animations, bones, seconds and loudness, where it is used, what is unused and what has no known origin (`kind=picture|model|sound|shader|font`, `query=…`).

`asset_make op=…` writes a new file, never over an old one unasked (`replace=true`):

| op | does |
|---|---|
| `atlas` | packs `paths` into one sheet with its JSON (`out`, `gap`) |
| `cutout` | takes away the background that is joined to the edge (`tolerance` 0.07) |
| `recolour` | puts every pixel into the nearest colour of the palette (`palette`) |
| `colours` | the main colours of a picture |
| `slice` | finds the frames of a sheet and writes their JSON |
| `scale` | pixel art `by` 2 to 16, without blur |
| `effect` | a sound from numbers: `effect={"preset":"hit","from_hz":180,"decay":0.3,"seed":4}`; presets `coin jump hit laser explosion powerup step click dash` |
| `loop` | runs the end of a WAV into its beginning (`seconds`) |
| `normalize` | brings a WAV to `loudness_db` (-16) |

`art_check path=…` says how much of a picture is on the palette and which colours are strays. Generate pictures with your image tool, then `cutout`, `recolour` and `art_check`. After every generated or downloaded asset: `asset_note path origin license author url generated={"prompt","model"}`.

3D: with Blender installed, `blender --background --python script.py` exports and renders; the numbers of the result stand in `assets`.
