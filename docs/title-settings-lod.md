# Fewer draws from the title's own detail settings

We are limited by the submitting thread, and its work grows with the number
of draws. The title decides how many objects it draws from a few of its own
settings. Lowering them cuts draws before our layer sees them. It needs **no
code**: the title reads them from its settings file at start.

Two community results, both on an RTX 3060:

| Source | Change | Draws a frame | Frame |
|---|---|---|---|
| trustno1-coder/VIctory-NVIDIA#446 (Xeon E5-2680 v3, no ReBAR) | `lodScale` 1.0 -> 0.6, `grassLod` 0.8 -> 0.4, three effects off | 5,945 -> 4,212 at one spot; p90 over the session 8,641 -> 5,603 | 172 -> 125 ms at that spot |
| ToLIManl/VIctory-Hydra ecbd78be7 / 85e7e07d8 (Ryzen 5 5600X) | `lodScale` 0.35, `smallCullThreshold` 2.5, `vehicleLodBias` 0.5 (bench); 0.25 / 3.5 / 1.5 (launcher), with lower shadows | 4,069 -> 2,674 (bench); 2,369 (launcher) | median 17.4 -> 21.7 fps |

Both are self-reported, one PC each, and Hydra's step also changed other
things. Neither result is image-equivalent (see "What the picture loses").
Nothing here has been measured on our PC yet.

Hydra does not edit the file. It patches the title's `ApplySettings` so that
the values it reads from these keys are replaced at load. That has the same
effect as editing the keys. We have the same thing as switches (below), for
A/B runs that should not touch the title's files.

## The file

```
<data_dir>\7952987A\storage\settings\settings.xml
```

- `<data_dir>` is `VICTORY_DATA_DIR` if set. Otherwise it is `[paths].data_dir`
  in `victory.toml`, and otherwise `%LOCALAPPDATA%\victory\data`. `victory
  config` prints it as `data_dir`. On our PC it is the `data_dir` of our
  `victory.toml`.
- `7952987A` is the title's ID. `apps/victory/src/run.rs` makes
  `<data_dir>\<ID>\storage`, and the title writes `settings\settings.xml`
  under it on its first start.
- The root element is `<rage__fwSystemSettingsCollection>`. The keys below
  are all inside its `<advancedGraphics>` element.

## Steps

1. Close the title. It reads the file at start, so a change applies on the
   next start.
2. Copy `settings.xml` to `settings.xml.orig` in the same folder.
3. In `<advancedGraphics>`, change only the `value` attributes below. Keep the
   format: floats with six decimals (`value="0.600000"`), booleans as
   `true` / `false`. Leave every other key as it is, including
   `versionMajor` / `versionMinor`.
4. Start the title, then compare `draws/frame` and the frame time in the
   frame-rate lines with a run on the original file, over the same walk.

To undo, copy `settings.xml.orig` back over `settings.xml`.

### Step A: the #446 set (the milder one)

| Key | Ours now | Set to |
|---|---|---|
| `lodScale` | `1.000000` | `0.600000` |
| `grassLod` | `0.800000` | `0.400000` |
| `shadowParticleShadows` | `true` | `false` |
| `motionBlur` | `true` | `false` |
| `waterReflectionSSR` | `true` | `false` |

### Step B: Hydra's values (more draws gone, more visible)

Apply on top of step A, or on its own.

| Key | Ours now | Hydra bench | Hydra launcher |
|---|---|---|---|
| `lodScale` | `1.000000` | `0.350000` | `0.250000` |
| `smallCullThreshold` | `1.000000` | `2.500000` | `3.500000` |
| `vehicleLodBias` | `0.000000` | `0.500000` | `1.500000` |

Hydra's labels call 0.50 the "stock" `lodScale`. The title's file on our PC
holds 1.0, and #446 also started from 1.0. So 0.35 is a deeper cut for us than
Hydra's notes suggest.

### A PowerShell edit (with the title closed)

```powershell
$f = "$env:LOCALAPPDATA\victory\data\7952987A\storage\settings\settings.xml"  # or your data_dir
Copy-Item $f "$f.orig"
$x = Get-Content $f -Raw
$set = @{ lodScale = '0.600000'; grassLod = '0.400000'; shadowParticleShadows = 'false';
          motionBlur = 'false'; waterReflectionSSR = 'false' }
foreach ($k in $set.Keys) { $x = $x -creplace "(<$k value=`")[^`"]*(`")", "`${1}$($set[$k])`${2}" }
[IO.File]::WriteAllText($f, $x)  # UTF-8 without a byte-order mark, as the title wrote it
```

Check the result with `Select-String $f -Pattern 'lodScale|grassLod|smallCull|vehicleLod'`.

## The same without editing the file: switches

These three are read at load. Each overrides what the file says for that key
only. Each is off without it (the title's own value is used), and `0` or
`off` also means off.

| Switch | Key it overrides | Range |
|---|---|---|
| `VICTORY_LOD_SCALE=<s>` | `lodScale` | 0.05 to 1.0 |
| `VICTORY_SMALL_CULL=<t>` | `smallCullThreshold` | 0.25 to 16 |
| `VICTORY_VEHICLE_LOD_BIAS=<b>` | `vehicleLodBias` | -2 to 4 |

The log says `detail: ... Done` for each place patched. If the title's bytes
differ (another build), it says `not patched` and the file's value stays.
`grassLod` and the three effects of step A have no switch, so they need the
file. The code is in `crates/victory-loader/src/detail.rs`.

## What the picture loses

- `lodScale` sets how far the detailed models reach:
  `clamp(lodScale, 0, 1) * 950 + 50` metres. That is 1,000 m at 1.0, 620 m
  at 0.6, 382 m at 0.35 and 288 m at 0.25. Lower-detail models, and their
  switch-over pop, come that much nearer.
- `grassLod`: grass thins out nearer.
- `smallCullThreshold`: the higher it is, the sooner small objects (litter,
  props) are culled with distance.
- `vehicleLodBias`: the higher it is, the lower the vehicle models picked at
  a given distance.
- Step A's three booleans turn off particle shadows, motion blur and
  screen-space water reflections.

Hydra calls its result "imperceptible" from PNG inspection. #446 reports no
artefacts from the change. Neither claim is a side-by-side comparison of the
same frames, so check pop-in on a drive and a walk in the open world.

## Notes

- #446 found that the edited values stay across starts. Changing graphics
  options in the title's own menu may write the file again, so check it after
  using that menu.
- Fewer draws mainly shortens the submitting thread's work (lists' steps,
  refreshes and compares all scale with draws). Lower shadows (another part
  of Hydra's preset) mostly saves card time instead, which is not our limit.
