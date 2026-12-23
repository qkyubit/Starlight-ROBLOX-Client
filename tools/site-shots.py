#!/usr/bin/env python3
"""Renders the launcher UI (launcher/ui) headless in Chromium into site/img/*.webp, the website's screenshots.

Never capture the user's desktop for these. State comes from a clean-profile run of the release build (dist/release.sh
leaves it unpacked; the dev build calls itself one under Updates), with a Roblox link so that it counts as installed:

    S=$(mktemp -d); mkdir -p $S/config/starlight $S/data/starlight/roblox
    ln -s "$(readlink ~/.local/share/starlight/roblox/current)" $S/data/starlight/roblox/current
    printf '[effects]\\nprofile = "Cinematic"\\n' > $S/config/starlight/config.toml
    mkdir -p $S/data/starlight/profiles/testing
    echo '{"profiles":[{"id":"main","name":"Main"},{"id":"testing","name":"Testing"}]}' > $S/data/starlight/profiles/profiles.json
    XDG_CONFIG_HOME=$S/config XDG_DATA_HOME=$S/data XDG_CACHE_HOME=$S/cache STARLIGHT_DEBUG_GUI=1 \\
      timeout -s KILL 10 target/release-build/pkg/starlight/bin/starlight > $S/gui.log 2>&1
    grep 'GUI send {"state"' $S/gui.log | tail -1 | sed 's/^starlight: GUI send //' > $S/state.json
    tools/site-shots.py $S/state.json $S

Then once more for the Network picture alone (`tools/site-shots.py $S/state.json $S network`), from a state with
`[proxy]` mode = "custom", address = "socks5://127.0.0.1:1080", game_traffic = true in the config: with such a proxy the
update check fails, and the other pictures would show that.
The launcher window is single: with one open, give this run its own XDG_RUNTIME_DIR (and WAYLAND_DISPLAY as a full path).
(needs chromium and ImageMagick's magick; run outside the sandbox). Paths in the state are shown as a player's defaults.
"""
import json, pathlib, subprocess, sys

repo = pathlib.Path(__file__).resolve().parent.parent
ui, out = repo / 'launcher/ui', repo / 'site/img'
state_file, prof = pathlib.Path(sys.argv[1]), sys.argv[2].rstrip('/')
raw = state_file.read_text().replace(prof + '/config', '~/.config').replace(prof + '/data', '~/.local/share').replace(prof + '/cache', '~/.cache')
state = json.loads(raw)['state']
state['about'] = [[k, 'installed' if k == 'Roblox' else v] for k, v in state['about']]
icon = (ui / 'icon.svg').read_text().replace('"', "'").replace('#', '%23').replace('\n', ' ')
html = ((ui / 'index.html').read_text().replace('/*STYLE*/', (ui / 'style.css').read_text()).replace('/*CUSTOM*/', '')
        .replace('data:image/svg+xml;base64,/*ICON*/', 'data:image/svg+xml;utf8,' + icon).replace('/*BODYCLASS*/', ''))

tab = lambda name: "document.querySelector('[data-tab=%s]').click();" % name
# Scroll the page's main column to a section heading (smooth scrolling does not finish headless).
go = lambda name: ("setTimeout(()=>{const m=document.querySelector('main');const h=[...document.querySelectorAll('section.active .tab.on h2')]"
                   ".find(e=>e.textContent.trim().toLowerCase()=='%s');m.scrollTop+=h.getBoundingClientRect().top-m.getBoundingClientRect().top-12;},300);" % name)
SHOTS = [('play', 'play', ''), ('settings', 'settings', ''), ('mods', 'mods', ''), ('upscaling', 'settings', tab('graphics') + go('upscaling')),
         ('effects', 'effects', ''),
         ('overlay', 'settings', tab('overlay')), ('region', 'settings', tab('overlay') + go('region')),
         ('flags', 'settings', tab('flags')),
         ('appearance', 'settings', tab('appearance')),
         ('network', 'settings', tab('network') + go('proxy'))]

work = pathlib.Path(prof)
for name, page, js in SHOTS:
    if sys.argv[3:] and name not in sys.argv[3:]:
        continue
    stub = ("<script>window.webkit={messageHandlers:{starlight:{postMessage(){}}}};"
            "addEventListener('load',()=>{starlight.receive({state:%s});"
            "document.querySelector('[data-page=%s]')?.click();%s});</script>" % (json.dumps(state), page, js))
    page_file, png = work / f'{name}.html', work / f'{name}.png'
    still = '<style>*, *::before, *::after { animation: none !important; transition: none !important }</style>'  # nothing half-way
    page_file.write_text(html.replace('<head>', '<head>' + stub, 1).replace('</head>', still + '</head>', 1))
    subprocess.run(['chromium', '--headless', '--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=2',
                    '--window-size=980,640', '--virtual-time-budget=3000', f'--screenshot={png}', page_file.as_uri()],
                   check=True, capture_output=True)
    subprocess.run(['magick', str(png), '-strip', '-quality', '88', str(out / f'{name}.webp')], check=True)
    print(name, 'ok')
