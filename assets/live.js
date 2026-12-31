/* EPGarr live updates (every page). The server announces changes over a WebSocket
   (api/live); the page then fetches itself and swaps in the marked parts that differ
   (data-live). Where WebSockets are not passed on, it asks api/state instead. */
(function () {
  var main = document.querySelector('main');
  var page = ((main && main.className.match(/page-([a-z]+)/)) || [])[1] || '';
  // Settings › Guides is drawn as a Settings page, but it shows builds: it follows the guide data.
  if (page === 'settings' && document.querySelector('.guide-list')) page = 'guides';
  // Which announcements concern this page, and whether its times ("3 min ago") need refreshing.
  var TOPICS = { dashboard: ['data'], guides: ['data'], activity: ['data'], settings: ['settings'], guide: ['guide'] }[page] || [];
  var TIMES = page === 'dashboard' || page === 'guides';
  var last = null, ws = null, fails = 0, retry = 0, polling = 0, opened = false;
  var light = document.getElementById('nav-live');

  function show(state) {
    if (!light) return;
    light.className = 'nav-live ' + state;
    light.title = state === 'on' ? 'Live: this page updates by itself'
      : state === 'poll' ? 'Updates every few seconds (no WebSocket here)'
      : 'Not connected; trying again';
  }

  // ---------- the menu: Activity light and new version

  function menu(m) {
    var a = document.getElementById('nav-activity');
    if (a && 'busy' in m) {
      a.classList.toggle('running', !!m.busy);
      a.title = m.busy ? 'Activity: ' + m.what + ' running' : 'Activity';
    }
    var v = document.getElementById('nav-version');
    if (v && m.version && !v.classList.contains('update')) {
      v.classList.add('update');
      v.title = 'You have ' + v.dataset.mine + '; version ' + m.version + ' is available on GitHub. Update with: docker compose pull, then docker compose up -d';
      v.textContent = '';
      var mine = document.createElement('span'), next = document.createElement('span');
      mine.textContent = 'v' + v.dataset.mine;
      mine.className = 'nav-mine';
      next.className = 'nav-new';
      next.textContent = 'v' + m.version + ' available';
      v.appendChild(mine); v.appendChild(next);
    }
  }

  // ---------- refreshing parts of the page

  // Never interrupt someone: typing, a dialog, an open menu or dragging.
  function inUse() {
    var f = document.activeElement;
    if (f && /^(INPUT|TEXTAREA|SELECT)$/.test(f.tagName) && !f.readOnly && !f.closest('dialog:not([open])')) return true;
    if (document.querySelector('dialog[open], details.ga-more[open], .dragging, .pick-btn[aria-expanded="true"]')) return true;
    return Array.prototype.some.call(document.querySelectorAll('main input, main select, main textarea'), function (i) {
      if (i.type === 'hidden' || i.readOnly || i.id === 'g-search' || i.id === 'sv-q' || i.className === 'pick-filter' || i.closest('dialog:not([open])')) return false;
      if (i.type === 'checkbox' || i.type === 'radio') return i.checked !== i.defaultChecked;
      if (i.type === 'file') return i.files.length > 0;
      if (i.tagName === 'SELECT') return Array.prototype.some.call(i.options, function (o) { return o.selected !== o.defaultSelected; }) && !!i.querySelector('option[selected]');
      return i.value !== i.defaultValue;
    });
  }
  function attr(el, from, name) {
    var v = from.getAttribute(name);
    if (v === null) el.removeAttribute(name);
    else if (el.getAttribute(name) !== v) el.setAttribute(name, v);
  }
  function swap(el, from) {
    ['class', 'title', 'disabled'].forEach(function (n) { attr(el, from, n); });
    if (el.innerHTML === from.innerHTML || el.dataset.liveHtml === from.innerHTML) return;
    if (el.contains(document.activeElement) && document.activeElement !== el && /^(INPUT|SELECT|TEXTAREA|BUTTON)$/.test(document.activeElement.tagName)) return;
    // Opened rows (Recent builds) stay open.
    var open = Array.prototype.map.call(el.querySelectorAll('tr.run-row[aria-expanded="true"]'), function (r) { return r.getAttribute('aria-controls'); });
    var old = {};
    el.querySelectorAll('.value, dd, td').forEach(function (n, i) { old[i] = n.textContent; });
    el.innerHTML = from.innerHTML;
    open.forEach(function (id) {
      var r = el.querySelector('tr[aria-controls="' + id + '"]'), d = document.getElementById(id);
      if (r && d) { r.setAttribute('aria-expanded', 'true'); d.hidden = false; }
    });
    // Numbers that changed light up for a moment.
    if (/^(tiles|g[fp]-|a[swc]-)/.test(el.dataset.live)) {
      var n = el.querySelectorAll('.value, dd');
      if (!n.length) { glow(el); }
      n.forEach(function (x, i) { if (old[i] !== undefined && old[i] !== x.textContent) glow(x); });
    }
  }
  function glow(el) {
    el.classList.remove('live-changed');
    void el.offsetWidth;
    el.classList.add('live-changed');
    setTimeout(function () { el.classList.remove('live-changed'); }, 1600);
  }
  function reorder(doc) {
    var box = document.querySelector('[data-live-order]'), want = doc.querySelector('[data-live-order]');
    if (!box || !want || document.querySelector('.dragging')) return;
    var ids = Array.prototype.map.call(want.querySelectorAll(':scope > [data-id]'), function (x) { return x.dataset.id; });
    var now = Array.prototype.map.call(box.querySelectorAll(':scope > [data-id]'), function (x) { return x.dataset.id; });
    if (ids.join() === now.join() || ids.slice().sort().join() !== now.slice().sort().join()) return;
    var tail = box.querySelector(':scope > :not([data-id])');
    ids.forEach(function (id) { box.insertBefore(box.querySelector(':scope > [data-id="' + id + '"]'), tail); });
  }

  var busy = false, again = false, reloadLater = 0;
  function reload() {
    clearTimeout(reloadLater);
    if (inUse()) { reloadLater = setTimeout(reload, 3000); return; }
    location.reload();
  }
  function refresh() {
    if (document.hidden) { again = true; return; }
    if (busy) { again = true; return; }
    busy = true;
    again = false;
    fetch(location.pathname + location.search, { credentials: 'same-origin', cache: 'no-store', headers: { 'X-EPG-Live': '1' } })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (t) {
        var doc = new DOMParser().parseFromString(t, 'text/html');
        var a = document.getElementById('live-sig'), b = doc.getElementById('live-sig');
        // Logged out, or the page itself changed (a guide was added, other settings, ...).
        if (a && !b) { reload(); return; }
        doc.querySelectorAll('[data-live]').forEach(function (from) {
          var el = document.querySelector('[data-live="' + from.dataset.live + '"]');
          if (el) swap(el, from);
        });
        reorder(doc);
        if (a && a.dataset.sig !== b.dataset.sig) reload();
        window.dispatchEvent(new CustomEvent('epg-live-swapped'));
      })
      .catch(function () {})
      .then(function () {
        busy = false;
        if (again) setTimeout(refresh, 700);
      });
  }
  document.addEventListener('visibilitychange', function () {
    if (document.hidden) return;
    if (again || TIMES) refresh();
    if (!ws) { fails = 0; connect(); }
  });
  if (TIMES) setInterval(function () { if (!document.hidden) refresh(); }, 60000);

  // ---------- forms: "are you sure?" and choosing a file that is sent at once

  document.addEventListener('submit', function (e) {
    var q = (e.submitter && e.submitter.dataset.confirm) || e.target.dataset.confirm;
    if (q && !confirm(q)) { e.preventDefault(); e.stopImmediatePropagation(); if (e.target.reset && e.target.id === 'bk-upload') e.target.reset(); }
  }, true);
  document.addEventListener('change', function (e) {
    if (e.target.matches('input[data-autosubmit]') && e.target.files.length) e.target.form.requestSubmit();
  });

  // ---------- messages

  function state(m) {
    menu(m);
    var first = last === null;
    // Made an admin or a viewer meanwhile: other pages and buttons apply.
    if (!first && ('data' in last) !== ('data' in m)) { last = m; reload(); return; }
    var changed = TOPICS.some(function (t) { return m[t] !== undefined && (first || last[t] !== m[t]); });
    var guide = !first && m.guide !== undefined && last.guide !== m.guide;
    last = m;
    if (changed && page !== 'guide') refresh();
    if (page === 'guide' && (first || guide)) {
      // The TV Guide reloads its own data and keeps your place; refresh() notices other changes.
      if (guide) window.dispatchEvent(new CustomEvent('epg-guide-changed'));
      refresh();
    }
  }
  function got(m) {
    if (m.t === 'bye') { reload(); return; }
    if (m.t === 'activity') { window.dispatchEvent(new CustomEvent('epg-activity', { detail: m.d })); return; }
    if (m.t === 'state') {
      state(m);
      if (m.d) window.dispatchEvent(new CustomEvent('epg-activity', { detail: m.d }));
    }
  }

  // ---------- connection

  function poll() {
    clearTimeout(polling);
    if (ws) return;
    var next = function () { polling = setTimeout(poll, document.hidden ? 30000 : 4000); };
    fetch('api/state?page=' + page, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) {
        if (r.status === 401) { reload(); throw new Error('login'); }
        if (!r.ok) throw new Error(r.status);
        return r.json();
      })
      .then(function (m) { if (!ws) show('poll'); got(m); }, function () { if (!ws) show('off'); })
      .then(next);
  }
  function connect() {
    clearTimeout(retry);
    if (ws || !window.WebSocket) { if (!ws) poll(); return; }
    var u = new URL('api/live?page=' + page, location.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    var s;
    try { s = new WebSocket(u.href); } catch (e) { poll(); return; }
    s.onopen = function () { ws = s; fails = 0; opened = true; clearTimeout(polling); show('on'); };
    s.onmessage = function (e) { try { got(JSON.parse(e.data)); } catch (x) {} };
    s.onclose = function () {
      ws = null;
      fails++;
      if (!opened || fails > 1) { if (!polling || fails === 2 || !opened) poll(); } else { show('off'); }
      // Try the socket again: quickly after a drop, rarely where it never works.
      retry = setTimeout(connect, opened ? Math.min(30000, 1000 * Math.pow(2, Math.min(fails, 5))) : 60000);
    };
  }
  window.addEventListener('pagehide', function () { if (ws) ws.close(); });
  window.addEventListener('pageshow', function (e) { if (e.persisted) { ws = null; connect(); } });
  show('off');
  connect();
})();
