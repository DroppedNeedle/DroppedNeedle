// The three ways to start a Code card by hand. Each is a complete card that
// runs as it is, and each line of its summary says what it shows.

export type StarterId = 'blank' | 'now' | 'random';

export interface Starter {
	id: StarterId;
	label: string;
	/** Three short lines on what it includes. */
	lines: readonly [string, string, string];
	code: string;
}

const BLANK = `<script type="application/json" id="dn-card">
{
  "api": 1,
  "name": "New card",
  "sizes": ["half", "three_quarter", "full"],
  "rows": [1, 2],
  "reads": [],
  "does": []
}
</script>
<style>
  .card { display: grid; place-content: center; gap: 0.5rem; height: 100%; text-align: center; }
  .card .dn-title { font-size: 3rem; }
</style>
<div class="card">
  <h1 class="dn-title">New card</h1>
  <p class="dn-kicker" id="size"></p>
</div>
<script type="module">
  const size = document.getElementById('size');
  const draw = () => {
    size.textContent = \`\${dn.size.w} x \${dn.size.h} · \${dn.size.look}\`;
  };
  dn.on('size', draw);
  draw();
</script>`;

const NOW_PLAYING = `<script type="application/json" id="dn-card">
{
  "api": 1,
  "name": "Now playing",
  "sizes": ["quarter", "half", "three_quarter", "full"],
  "rows": [1, 2],
  "reads": ["player.now"],
  "does": ["control"]
}
</script>
<style>
  .deck { display: grid; grid-template-columns: auto 1fr; align-items: center; gap: 1.25rem; height: 100%; padding: 1rem; }
  .disc { width: 7rem; aspect-ratio: 1; border-radius: 50%; border: 1px solid var(--dn-line);
    background: repeating-radial-gradient(circle, var(--color-base-300) 0 2px, var(--color-base-100) 2px 5px);
    cursor: pointer; animation: spin 1.8s linear infinite; animation-play-state: paused; }
  .playing .disc { animation-play-state: running; }
  [data-reduced-motion='true'] .disc { animation: none; }
  .deck[data-look='narrow'] { grid-template-columns: 1fr; justify-items: center; text-align: center; }
  @keyframes spin { to { transform: rotate(360deg); } }
</style>
<div class="deck" id="deck">
  <button class="disc" aria-label="Play or pause"></button>
  <div>
    <p class="dn-kicker">Now playing</p>
    <h2 class="dn-title" id="title">Nothing playing</h2>
    <p class="dn-kicker" id="artist"></p>
  </div>
</div>
<script type="module">
  const deck = document.getElementById('deck');
  function draw(now) {
    deck.dataset.look = dn.size.look;
    deck.classList.toggle('playing', now.playing && dn.visible);
    document.getElementById('title').textContent = now.track?.title ?? 'Nothing playing';
    document.getElementById('artist').textContent = now.track?.artist ?? '';
  }
  dn.on('player', draw);
  dn.on('size', () => draw(dn.player.state));
  dn.on('visibility', () => draw(dn.player.state));
  deck.querySelector('.disc').onclick = () => dn.player.toggle().catch((e) => dn.log(e.message));
  draw(dn.player.state);
</script>`;

const RANDOM_ALBUM = `<script type="application/json" id="dn-card">
{
  "api": 1,
  "name": "Random album",
  "sizes": ["half", "three_quarter", "full"],
  "rows": [1, 2],
  "reads": ["library.albums"],
  "does": ["play", "open"]
}
</script>
<style>
  .pick { display: grid; grid-template-columns: auto 1fr; align-items: center; gap: 1.25rem; height: 100%; padding: 1rem; }
  .pick .dn-cover { width: 10rem; aspect-ratio: 1; object-fit: cover; }
  .acts { display: flex; gap: 0.5rem; margin-top: 0.75rem; }
</style>
<div class="pick" id="pick"><p class="dn-kicker">Loading</p></div>
<script type="module">
  const pick = document.getElementById('pick');
  const make = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  };
  try {
    const { items } = await dn.read('library.albums', { sort: 'random', limit: 1 });
    const album = items[0];
    if (!album) {
      pick.replaceChildren(make('p', 'dn-kicker', 'No albums yet.'));
    } else {
      const ref = {
        kind: 'album',
        id: album.id,
        art_missing: album.art_missing,
        release_group_mbid: album.release_group_mbid
      };
      const img = make('img', 'dn-cover');
      img.alt = '';
      const info = make('div');
      const acts = make('div', 'acts');
      const playBtn = make('button', 'dn-btn dn-btn--play', 'Play');
      const openBtn = make('button', 'dn-btn', 'Open');
      acts.append(playBtn, openBtn);
      info.append(
        make('p', 'dn-kicker', 'Random album'),
        make('h2', 'dn-title', album.title),
        make('p', 'dn-kicker', album.artist_name),
        acts
      );
      pick.replaceChildren(img, info);
      const cover = await dn.cover(ref, { size: 250 });
      if (cover) img.src = cover;
      else img.remove();
      const report = (error) => dn.log(error.message);
      playBtn.onclick = () => dn.player.play(ref).catch(report);
      openBtn.onclick = () => dn.open(\`/album/\${album.id}\`).catch(report);
    }
  } catch (error) {
    pick.replaceChildren(make('p', 'dn-kicker', 'Could not read the library.'));
    dn.log(error.message);
  }
</script>`;

export const STARTERS: readonly Starter[] = [
	{
		id: 'blank',
		label: 'Blank shell',
		lines: [
			'A manifest with no reads or actions',
			'A title that shows its own size',
			"dn.on('size') wired up"
		],
		code: BLANK
	},
	{
		id: 'now',
		label: 'Now playing',
		lines: [
			'Reads player.now, does control',
			'A record that turns while music plays',
			'Click it to play or pause'
		],
		code: NOW_PLAYING
	},
	{
		id: 'random',
		label: 'Random album',
		lines: [
			'Reads library.albums, does play and open',
			'One shuffled album with its cover',
			'Play and Open buttons'
		],
		code: RANDOM_ALBUM
	}
];

export function starterById(id: StarterId): Starter {
	return STARTERS.find((starter) => starter.id === id) ?? STARTERS[0]!;
}
