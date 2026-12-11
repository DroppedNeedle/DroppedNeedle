(() => {
	const doc = document;
	const root = doc.documentElement;
	const $ = (selector, within = doc) => within.querySelector(selector);
	const $$ = (selector, within = doc) => [...within.querySelectorAll(selector)];
	const rows = $$('.songs > li:not(.disc)');
	if (!rows.length) return;
	root.classList.add('js');
	$$('[data-js]').forEach((part) => (part.hidden = false));
	$$('.t').forEach((button) => (button.disabled = false));
	// Every song plays through this one element; each row's own player stays
	// for scripts off and is never loaded here.
	const player = new Audio();
	const songs = rows.map((li) => ({
		li,
		src: $('audio', li).getAttribute('src'),
		title: $('.tt', li).textContent,
		artist: li.dataset.artist,
		album: li.dataset.album,
		cover: li.dataset.cover,
		length: $('.d', li).textContent
	}));
	const session = navigator.mediaSession;
	if (navigator.audioSession) navigator.audioSession.type = 'playback';

	const REPEAT = { off: 'Repeat: off', all: 'Repeat the queue', one: 'Repeat this song' };
	const natural = () => songs.map((_, index) => index);
	// `order` is the list's order or a shuffle of it; `pos` the place in it.
	// Songs queued from a menu play first, in `upnext`, then `order` goes on.
	let order = natural();
	let pos = 0;
	let current = -1;
	let upnext = [];
	let back = [];
	let shuffle = false;
	let repeat = 'off';
	let failed = 0;
	const bar = $('.bar');
	const seek = $('.seek', bar);
	const dialog = $('dialog.q');
	const toast = $('.toast');
	let toastTimer = 0;

	const clock = (seconds) => {
		const whole = Math.max(0, Math.floor(seconds || 0));
		return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}`;
	};
	const play = () => player.play().catch(() => show());
	const mixed = (first) => {
		const rest = natural().filter((index) => index !== first);
		for (let i = rest.length - 1; i > 0; i--) {
			const j = Math.floor(Math.random() * (i + 1));
			[rest[i], rest[j]] = [rest[j], rest[i]];
		}
		return first < 0 ? rest : [first, ...rest];
	};
	const say = (text) => {
		toast.textContent = text;
		clearTimeout(toastTimer);
		toastTimer = setTimeout(() => (toast.textContent = ''), 2000);
	};

	function start(index, fromBack) {
		if (current !== index) {
			if (current >= 0 && !fromBack) back.push(current);
			current = index;
			const { src, title, artist, album, cover } = songs[index];
			player.src = src;
			if (session) session.metadata = new MediaMetadata({ title, artist, album, artwork: cover ? [{ src: cover }] : [] });
		} else if (player.error) {
			// Asked again after it failed: try the song afresh.
			player.load();
		}
		play();
		show();
	}
	function playFrom(index) {
		pos = Math.max(0, order.indexOf(index));
		start(index);
	}
	function advance(ended) {
		if (ended && repeat === 'one') {
			play();
		} else if (upnext.length) {
			start(upnext.shift());
		} else if (pos + 1 < order.length) {
			start(order[++pos]);
		} else if (repeat === 'all') {
			if (shuffle) order = mixed(-1);
			pos = 0;
			start(order[0]);
		} else {
			show();
		}
	}
	function previous() {
		if (back.length && player.currentTime <= 3) {
			const index = back.pop();
			if (order.includes(index)) pos = order.indexOf(index);
			start(index, true);
		} else if (current >= 0) {
			player.currentTime = 0;
		}
	}
	function toggle() {
		if (current < 0) playFrom(order[0]);
		else if (player.paused) start(current);
		else player.pause();
	}
	function setShuffle(on) {
		shuffle = on;
		order = on ? mixed(current) : natural();
		pos = Math.max(0, order.indexOf(current));
		show();
	}

	function tick() {
		const length = Number.isFinite(player.duration) ? player.duration : 0;
		seek.max = String(length);
		if (!seek.matches(':active')) seek.value = String(player.currentTime);
		$('.bp', bar).textContent = clock(player.currentTime);
		// The length is rounded as the server rounds the row's; until the audio
		// says, it is the row's.
		$('.bl', bar).textContent = length ? clock(Math.round(length)) : songs[current < 0 ? order[0] : current].length || '0:00';
	}
	function line(index, ...buttons) {
		const li = doc.createElement('li');
		const text = doc.createElement('div');
		const title = doc.createElement('p');
		const artist = doc.createElement('p');
		title.className = 'qt';
		artist.className = 'qa';
		title.textContent = songs[index].title;
		artist.textContent = songs[index].artist;
		text.append(title, artist);
		li.append(...buttons.slice(0, 1), text, ...buttons.slice(1));
		return li;
	}
	function button(className, label, act, text) {
		const made = doc.createElement('button');
		made.type = 'button';
		made.className = className;
		made.setAttribute('aria-label', label);
		made.dataset.act = act;
		made.textContent = text;
		return made;
	}
	function fill() {
		$('.qnow', dialog).replaceChildren(...(current < 0 ? [] : [line(current)]));
		$('.qup', dialog).hidden = !upnext.length;
		$('.qlist', dialog).replaceChildren(
			...upnext.map((index, at) => {
				const title = songs[index].title;
				const handle = button('ic h', `Move ${title}: drag, or use the arrow keys`, 'hold', '');
				const li = line(index, handle, button('ic', `Remove ${title} from the queue`, 'drop', '×'));
				li.dataset.i = String(index);
				li.dataset.at = String(at);
				return li;
			})
		);
		$('.qthen', dialog).replaceChildren(...order.slice(pos + 1, pos + 21).map((index) => line(index)));
	}
	function show() {
		root.classList.toggle('playing', !player.paused);
		songs.forEach((song, index) => {
			song.li.classList.toggle('now', index === current);
			if (index === current) song.li.setAttribute('aria-current', 'true');
			else song.li.removeAttribute('aria-current');
		});
		const song = songs[current < 0 ? order[0] : current];
		$('.bn', bar).textContent = song.title;
		$('.ba', bar).textContent = song.artist;
		const cover = $('.bc', bar);
		cover.hidden = !song.cover;
		if (song.cover && cover.getAttribute('src') !== song.cover) cover.src = song.cover;
		const label = player.paused ? 'Play' : 'Pause';
		$$('[data-act=toggle]').forEach((each) => each.setAttribute('aria-label', label));
		$$('[data-act=shuffle]').forEach((each) => each.setAttribute('aria-pressed', String(shuffle)));
		$$('[data-act=repeat]').forEach((each) => {
			each.dataset.mode = repeat;
			each.setAttribute('aria-label', REPEAT[repeat]);
			each.title = REPEAT[repeat];
		});
		$('.qn', bar).textContent = upnext.length ? String(upnext.length) : '';
		$('[data-act=open-queue]', bar).setAttribute(
			'aria-label',
			upnext.length ? `Queue, ${upnext.length} added` : 'Queue'
		);
		tick();
		if (dialog.open) fill();
	}
	function moveQueued(from, to) {
		if (to < 0 || to >= upnext.length) return;
		const [index] = upnext.splice(from, 1);
		upnext.splice(to, 0, index);
		show();
		$$('.qlist .h', dialog)[to]?.focus();
	}

	player.addEventListener('timeupdate', tick);
	player.addEventListener('durationchange', tick);
	player.addEventListener('play', show);
	player.addEventListener('pause', show);
	// A song that plays after all (the network came back) is marked no more.
	player.addEventListener('playing', () => {
		const { li, length } = songs[current];
		failed = 0;
		if (li.classList.contains('gone')) $('.d', li).textContent = length;
		li.classList.remove('gone');
	});
	player.addEventListener('ended', () => advance(true));
	// A song that left the library answers 404: mark it and go on. A second
	// failure in a row means the link closed or the network went, so stop.
	player.addEventListener('error', () => {
		const { li, title } = songs[current];
		// A failed load leaves the element unpaused; pause it so the bar says so.
		player.pause();
		li.classList.add('gone');
		$('.d', li).textContent = 'Unavailable';
		say(`${title} isn't available`);
		if (++failed < 2) advance(false);
		else show();
	});
	seek.addEventListener('input', () => current >= 0 && (player.currentTime = Number(seek.value)));
	// A phone's lock screen and headset buttons drive the same player.
	if (session) {
		session.setActionHandler('play', () => (current < 0 ? playFrom(order[0]) : start(current)));
		session.setActionHandler('pause', () => player.pause());
		session.setActionHandler('previoustrack', previous);
		session.setActionHandler('nexttrack', () => advance(false));
	}
	doc.addEventListener('click', (event) => {
		const control = event.target.closest('[data-act]');
		if (!control) {
			// A click on the backdrop, outside the sheet, closes the queue.
			const box = dialog.getBoundingClientRect();
			const outside =
				event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom;
			if (event.target === dialog && outside) dialog.close();
			return;
		}
		const li = control.closest('.songs > li');
		const index = li ? rows.indexOf(li) : -1;
		const menu = control.closest('details');
		if (menu) menu.open = false;
		switch (control.dataset.act) {
			case 'play-all':
				// Play always starts the list from its first song, at the start.
				setShuffle(false);
				if (current === 0) player.currentTime = 0;
				playFrom(0);
				break;
			case 'shuffle-all':
				shuffle = true;
				order = mixed(-1);
				pos = 0;
				start(order[0]);
				break;
			case 'row':
				playFrom(index);
				break;
			case 'next-up':
				upnext.unshift(index);
				say(`Plays next: ${songs[index].title}`);
				show();
				break;
			case 'queue':
				upnext.push(index);
				say(`Added to the queue: ${songs[index].title}`);
				show();
				break;
			case 'toggle':
				toggle();
				break;
			case 'next':
				advance(false);
				break;
			case 'prev':
				previous();
				break;
			case 'shuffle':
				setShuffle(!shuffle);
				break;
			case 'repeat':
				repeat = { off: 'all', all: 'one', one: 'off' }[repeat];
				show();
				break;
			case 'open-queue':
				fill();
				dialog.showModal();
				break;
			case 'close-queue':
				dialog.close();
				break;
			case 'clear':
				upnext = [];
				show();
				$('[data-act=close-queue]', dialog).focus();
				break;
			case 'drop':
				upnext.splice(Number(control.closest('li').dataset.at), 1);
				show();
				$('[data-act=close-queue]', dialog).focus();
				break;
		}
	});
	// A queued song moves with the arrow keys on its handle, or by dragging it.
	const list = $('.qlist', dialog);
	list.addEventListener('keydown', (event) => {
		const handle = event.target.closest('.h');
		if (!handle || !['ArrowUp', 'ArrowDown'].includes(event.key)) return;
		event.preventDefault();
		const at = Number(handle.closest('li').dataset.at);
		moveQueued(at, at + (event.key === 'ArrowUp' ? -1 : 1));
	});
	list.addEventListener('pointerdown', (event) => {
		const handle = event.target.closest('.h');
		if (!handle) return;
		const li = handle.closest('li');
		handle.setPointerCapture(event.pointerId);
		li.classList.add('lift');
		const move = (moved) => {
			const over = doc.elementFromPoint(moved.clientX, moved.clientY)?.closest('.qlist li');
			if (!over || over === li) return;
			// The other row moves, so the held one keeps its pointer.
			const middle = over.getBoundingClientRect().top + over.offsetHeight / 2;
			const below = over.compareDocumentPosition(li) & Node.DOCUMENT_POSITION_PRECEDING;
			if (below && moved.clientY > middle) list.insertBefore(over, li);
			else if (!below && moved.clientY < middle) list.insertBefore(over, li.nextSibling);
		};
		const drop = () => {
			handle.removeEventListener('pointermove', move);
			handle.removeEventListener('pointerup', drop);
			handle.removeEventListener('pointercancel', drop);
			upnext = $$('li', list).map((each) => Number(each.dataset.i));
			show();
		};
		handle.addEventListener('pointermove', move);
		handle.addEventListener('pointerup', drop);
		handle.addEventListener('pointercancel', drop);
	});
	// One song menu is open at a time.
	doc.addEventListener(
		'toggle',
		(event) => {
			if (event.target.open) $$('details.m[open]').forEach((other) => other !== event.target && (other.open = false));
		},
		true
	);
	const find = $('.find');
	find?.addEventListener('input', () => {
		const words = find.value.trim().toLowerCase();
		rows.forEach((li) => (li.hidden = !!words && !$('.t', li).textContent.toLowerCase().includes(words)));
		$$('.disc').forEach((disc) => (disc.hidden = !!words));
	});
	show();
})();
