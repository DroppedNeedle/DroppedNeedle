(() => {
  const base = location.pathname.replace(/\/+$/, '');
  const sig = '?sig=' + encodeURIComponent(new URLSearchParams(location.search).get('sig') || '');
  const $ = (id) => document.getElementById(id);
  const note = (text) => Object.assign(document.createElement('p'), { className: 'muted', textContent: text });

  const POLL_MS = 5000;
  const TIMEOUT_MS = 8000;
  const SEARCH_MS = 300;
  const OFFLINE = "Can't reach the server. Trying again.";
  const SLOW = 'One moment, then try again.';
  const NO_COOKIE = "Your browser blocks this page's cookie. Open the link in another one.";
  const JOIN_GONE = "Couldn't join. Ask the host for the link again.";
  const OVER = 'This Jam has ended.';

  const joinForm = $('join');
  const nameIn = joinForm.elements.name;
  const codeIn = joinForm.elements.code;
  const joinBtn = joinForm.querySelector('button');
  const qIn = $('q');

  let view = 'loading';
  let state = null;
  let pollTimer = null;
  let polling = false;
  let retryTimer = null;
  let searchTimer = null;
  let searchAbort = null;
  let searchSeq = 0;

  function readHashCode() {
    const val = (new URLSearchParams(location.hash.replace(/^#/, '')).get('code') || '').trim();
    const digits = val.replace(/\s+/g, '');
    return /^\d{6}$/.test(digits) ? digits.slice(0, 3) + ' ' + digits.slice(3) : val;
  }

  function showMsg(id, text, cls) {
    const el = $(id);
    if (cls) el.className = cls;
    el.textContent = text;
    el.hidden = !text;
  }

  function setFormMsg(text, badCode, muted) {
    codeIn.className = badCode ? 'code bad' : 'code';
    codeIn.setAttribute('aria-invalid', badCode ? 'true' : 'false');
    showMsg('form-err', text, muted ? 'muted' : 'oops');
  }

  function showView(next) {
    view = next;
    $('title').hidden = false;
    $('loading').hidden = next !== 'loading';
    joinForm.hidden = next !== 'join';
    $('door').hidden = next !== 'waiting' && next !== 'over';
    $('in').hidden = next !== 'in';
    $('who').hidden = next !== 'in';
    if (next !== 'in' && next !== 'over') {
      $('title').textContent = 'Join a Jam';
      document.title = 'Join a Jam';
    }
    if (!polls()) clearTimeout(pollTimer);
  }

  const polls = () => view !== 'join' && view !== 'over';

  // The guest is out. While the link works the page asks for the code again. Once it
  // does not, the server tells nobody why, so the page they have open says it.
  async function leave() {
    if ((await api(sig)).kind !== 'gone') return location.reload();
    showMsg('banner', '');
    $('door').textContent = OVER;
    showView('over');
  }

  function row(song, act) {
    const el = $('row-tpl').content.firstElementChild.cloneNode(true);
    if (act === 'now') el.classList.add('now');
    el.querySelector('.tt').textContent = song.title;
    el.querySelector('.ta').textContent = song.artist;
    const btn = el.querySelector('button');
    if (act === 'suggest') {
      btn.hidden = false;
      btn.replaceChildren($('plus-tpl').content.cloneNode(true), document.createTextNode('Suggest'));
      btn.setAttribute('aria-label', 'Suggest ' + song.title);
      btn.onclick = () => suggest(song, btn);
    } else if (act === 'remove') {
      btn.hidden = false;
      btn.classList.add('plain');
      btn.textContent = 'Take out';
      btn.dataset.songId = String(song.id);
      btn.setAttribute('aria-label', 'Take out ' + song.title);
      btn.onclick = () => takeOut(song.id, btn);
    } else {
      btn.remove();
    }
    return el;
  }

  async function api(subpath, opts = {}) {
    const ac = opts.ac || new AbortController();
    const timer = setTimeout(() => ac.abort(), TIMEOUT_MS);
    const init =
      opts.json !== undefined
        ? {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(opts.json),
            signal: ac.signal,
          }
        : { method: opts.method || 'GET', signal: ac.signal };
    try {
      const res = await fetch(base + subpath, init);
      if (res.status === 204) return { ok: true, status: 204 };
      if (res.status === 200) {
        const data = await res.json().catch(() => null);
        return data ? { ok: true, status: 200, data } : { kind: 'offline' };
      }
      if (res.status === 409) {
        const data = await res.json().catch(() => null);
        return { kind: 'conflict', message: data?.message || '' };
      }
      if (res.status === 429) {
        const secs = Math.max(1, parseInt(res.headers.get('retry-after') || '2', 10) || 2);
        return { kind: 'limited', retryMs: secs * 1000 + Math.floor(Math.random() * 1000) };
      }
      if (res.status === 404 && res.headers.get('x-request-id')) return { kind: 'gone' };
      return { kind: 'offline' };
    } catch {
      return { kind: 'offline' };
    } finally {
      clearTimeout(timer);
    }
  }

  function handleActionErr(res, fallback) {
    if (res.kind === 'conflict') showMsg('notice', res.message || fallback, 'oops');
    else if (res.kind === 'limited') showMsg('notice', SLOW, 'muted');
    else if (res.kind === 'gone') leave();
    else showMsg('banner', OFFLINE);
  }

  function schedulePoll(ms) {
    clearTimeout(pollTimer);
    if (document.visibilityState === 'visible' && polls()) {
      pollTimer = setTimeout(pollNow, ms || POLL_MS);
    }
  }

  function applyState(data, focusSec) {
    if (state && data.revision < state.revision) return;
    if (location.hash) history.replaceState(null, '', location.pathname + location.search);
    showMsg('banner', '');
    state = data;
    if (data.status === 'waiting') {
      $('door').textContent = 'Waiting for ' + (data.host_name || 'the host') + ' to let you in';
      return showView('waiting');
    }
    if (data.status !== 'in') return;

    const active = document.activeElement;
    const keepId = active?.dataset?.songId;
    const sec = focusSec || (keepId && active.closest('section'));
    const inSearch =
      focusSec === 'search' ||
      Boolean(active && ($('search-wrap').contains(active) || $('hits').contains(active)));

    showView('in');
    $('who').textContent = "You're " + data.name;
    $('title').textContent = data.jam_name;
    document.title = data.jam_name || 'Jam';
    $('now-cap').textContent = data.is_playing ? 'Playing now' : 'Paused';
    $('now').replaceChildren(data.playing ? row(data.playing, 'now') : note('Nothing is playing'));

    const atLimit = data.used >= data.limit;
    $('cap-msg').textContent = 'You have ' + data.limit + ' songs still to play.';
    $('cap-msg').hidden = !atLimit;
    $('search-wrap').hidden = atLimit;
    $('hits').hidden = atLimit;

    $('wait-sec').hidden = data.waiting.length === 0;
    $('wait-n').textContent = String(data.waiting.length);
    $('wait-list').replaceChildren(...data.waiting.map((s) => row(s, 'remove')));

    $('next-n').textContent = String(data.up_next_total);
    if (data.up_next_total === 0) {
      $('next-list').replaceChildren(note('Nothing next. Suggest a song.'));
      $('next-more').hidden = true;
    } else {
      $('next-list').replaceChildren(...data.up_next.map((s) => row(s, s.mine ? 'remove' : null)));
      const hidden = data.up_next_total - data.up_next.length;
      showMsg('next-more', hidden > 0 ? 'and ' + hidden + ' more' : '');
    }

    if (atLimit && inSearch) {
      $('cap-msg').focus({ preventScroll: true });
    } else if (sec && typeof sec !== 'string') {
      const same = keepId && $('in').querySelector('button[data-song-id="' + keepId + '"]');
      (same || (!sec.hidden && sec.querySelector('button')) || (atLimit ? $('cap-msg') : qIn))
        .focus({ preventScroll: true });
    }
  }

  function cancelRetry() {
    if (!retryTimer) return;
    clearTimeout(retryTimer);
    retryTimer = null;
    joinBtn.disabled = false;
  }

  async function submitJoin() {
    if (joinBtn.disabled) return;
    cancelRetry();
    setFormMsg('', false, false);
    joinBtn.disabled = true;

    const res = await api('/join' + sig, { json: { name: nameIn.value, code: codeIn.value } });
    if (res.ok) {
      const check = await api('/now' + sig);
      joinBtn.disabled = false;
      if (check.ok && check.data) {
        applyState(check.data);
        schedulePoll();
      } else {
        setFormMsg(check.kind === 'gone' ? NO_COOKIE : OFFLINE, false, false);
      }
      return;
    }
    if (res.kind === 'limited') {
      setFormMsg('Busy right now. Trying again...', false, true);
      retryTimer = setTimeout(() => {
        retryTimer = null;
        joinBtn.disabled = false;
        submitJoin();
      }, res.retryMs);
      return;
    }
    joinBtn.disabled = false;
    if (res.kind === 'conflict') {
      const msg = res.message || "That code didn't work. Check it with the host.";
      setFormMsg(msg, /code/i.test(msg), false);
    } else {
      setFormMsg(res.kind === 'gone' ? JOIN_GONE : OFFLINE, false, false);
    }
  }

  async function runSearch(query, seq) {
    const ac = new AbortController();
    searchAbort = ac;
    const res = await api('/songs' + sig + '&q=' + encodeURIComponent(query), { ac });
    if (searchAbort === ac) searchAbort = null;
    if (seq !== searchSeq) return;
    if (res.ok && res.data) {
      showMsg('banner', '');
      $('hits').replaceChildren(
        ...(res.data.songs.length
          ? res.data.songs.map((hit) => row(hit, 'suggest'))
          : [note('No songs found')]),
      );
    } else {
      handleActionErr(res, '');
    }
  }

  async function suggest(hit, btn) {
    const hadFocus = document.activeElement === btn;
    btn.disabled = true;
    const prevWait = new Set((state?.waiting || []).map((s) => s.id));
    const res = await api('/songs' + sig, { json: { track: hit.id } });
    btn.disabled = false;
    if (res.ok && res.data) {
      const waits = res.data.waiting.some((s) => !prevWait.has(s.id));
      showMsg('notice', hit.title + (waits ? ' is waiting for the host' : ' is up next'), 'muted');
      applyState(res.data, hadFocus ? 'search' : null);
      if (hadFocus && !$('hits').hidden && document.activeElement === document.body) {
        btn.focus({ preventScroll: true });
      }
      return;
    }
    handleActionErr(res, "Couldn't suggest that song.");
    if (hadFocus && document.activeElement === document.body) btn.focus({ preventScroll: true });
  }

  async function takeOut(songId, btn) {
    const sec = document.activeElement === btn ? btn.closest('section') : null;
    btn.disabled = true;
    const res = await api('/songs/' + encodeURIComponent(String(songId)) + sig, { method: 'DELETE' });
    if (res.ok && res.data) {
      showMsg('notice', '');
      return applyState(res.data, sec);
    }
    btn.disabled = false;
    handleActionErr(res, "That song can't be taken out.");
    if (sec && document.activeElement === document.body) btn.focus({ preventScroll: true });
    if (res.kind === 'conflict') pollNow();
  }

  async function pollNow() {
    if (polling) return;
    polling = true;
    const rev = state ? '&rev=' + state.revision : '';
    const res = await api('/now' + sig + rev);
    polling = false;
    let delay = POLL_MS;
    if (res.ok) {
      if (res.status === 204) {
        if (location.hash) history.replaceState(null, '', location.pathname + location.search);
        showMsg('banner', '');
      } else if (res.data) applyState(res.data);
    } else if (res.kind === 'gone') {
      return view === 'loading' ? showView('join') : leave();
    } else if (res.kind === 'limited') {
      delay = res.retryMs;
    } else {
      showMsg('banner', OFFLINE);
    }
    schedulePoll(delay);
  }

  codeIn.value = readHashCode();
  nameIn.addEventListener('input', cancelRetry);
  codeIn.addEventListener('input', () => {
    codeIn.className = 'code';
    codeIn.setAttribute('aria-invalid', 'false');
    cancelRetry();
  });
  joinForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    submitJoin();
  });
  qIn.addEventListener('input', () => {
    clearTimeout(searchTimer);
    if (searchAbort) searchAbort.abort();
    const seq = ++searchSeq;
    const trimmed = qIn.value.trim();
    if (trimmed.length < 2) return $('hits').replaceChildren();
    searchTimer = setTimeout(() => runSearch(trimmed, seq), SEARCH_MS);
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') clearTimeout(pollTimer);
    else if (polls()) pollNow();
  });

  showView('loading');
  pollNow();
})();
