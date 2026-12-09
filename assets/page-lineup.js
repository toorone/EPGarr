// Local Lineup: search the providers, filter and tick the channels.
(function () {
  'use strict';
  var all = document.getElementById('ln-all');
  var rows = function () { return document.querySelectorAll('#ln-form tbody tr'); };
  if (all) {
    var shown = function () {
      var out = [], r = rows();
      for (var i = 0; i < r.length; i++) if (!r[i].hidden) out.push(r[i].querySelector('input[name="keep"]'));
      return out;
    };
    var sync = function () {
      var b = shown(), on = 0;
      for (var i = 0; i < b.length; i++) if (b[i].checked) on++;
      all.checked = b.length > 0 && on === b.length;
      all.indeterminate = on > 0 && on < b.length;
    };
    // Ticks or unticks the channels that are shown.
    all.addEventListener('change', function () {
      var b = shown();
      for (var i = 0; i < b.length; i++) b[i].checked = all.checked;
    });
    document.getElementById('ln-form').addEventListener('change', function (e) { if (e.target.name === 'keep') sync(); });

    var q = document.getElementById('ln-q'), filter = '';
    var apply = function () {
      var text = q.value.trim().toLowerCase(), r = rows();
      for (var i = 0; i < r.length; i++) {
        r[i].hidden = (filter && r[i].dataset.st !== filter) || (text && r[i].dataset.q.indexOf(text) < 0);
      }
      sync();
    };
    q.addEventListener('input', apply);
    var segs = document.querySelectorAll('.ln-f');
    for (var i = 0; i < segs.length; i++) {
      segs[i].addEventListener('click', function () {
        for (var j = 0; j < segs.length; j++) segs[j].classList.toggle('active', segs[j] === this);
        filter = this.dataset.f;
        apply();
      });
    }
    sync();
  }

  var pq = document.getElementById('ln-prov-q');
  if (pq) {
    var provs = document.querySelectorAll('#ln-provs .ln-prov'), none = document.getElementById('ln-prov-none');
    pq.addEventListener('input', function () {
      var words = pq.value.trim().toLowerCase().split(/\s+/), any = false;
      for (var i = 0; i < provs.length; i++) {
        var hay = provs[i].dataset.q, hit = true;
        for (var w = 0; w < words.length; w++) if (words[w] && hay.indexOf(words[w]) < 0) hit = false;
        provs[i].hidden = !hit;
        any = any || hit;
      }
      none.hidden = any;
    });
    // Enter in the search box chooses the only match instead of sending the form.
    pq.addEventListener('keydown', function (e) {
      if (e.key !== 'Enter') return;
      e.preventDefault();
      var vis = [];
      for (var i = 0; i < provs.length; i++) if (!provs[i].hidden) vis.push(provs[i]);
      if (vis.length === 1) vis[0].querySelector('input').checked = true;
    });
  }

  // Changes are saved in the background and the row is changed in place.
  var form = document.getElementById('ln-form');
  var csrfOf = function () { var c = document.querySelector('#ln-match input[name=csrf]'); return c ? c.value : ''; };
  function toast(text, bad) {
    var t = document.createElement('div');
    t.className = 'toast' + (bad ? ' bad' : '');
    t.textContent = text;
    document.body.appendChild(t);
    setTimeout(function () { t.remove(); }, 2200);
  }
  function send(fields, done) {
    var fd = new FormData();
    fd.append('csrf', csrfOf());
    fd.append('tab', (form && form.dataset.tab) || '1');
    for (var k in fields) {
      if (Array.isArray(fields[k])) fields[k].forEach(function (v) { fd.append(k, v); });
      else fd.append(k, fields[k]);
    }
    return fetch('lineup', { method: 'POST', body: fd, headers: { 'x-epgarr-ajax': '1' }, credentials: 'same-origin' })
      .then(function (r) { return r.json(); })
      .then(function (j) {
        if (!j.ok) { toast(j.msg || 'Could not save.', true); return; }
        if (j.row) {
          var tr = document.querySelector('#ln-form tr[data-tvg="' + CSS.escape(fields.tvg || (fields.pair || '').split('\n')[0]) + '"]');
          if (tr) {
            var tmp = document.createElement('tbody');
            tmp.innerHTML = j.row;
            var nr = tmp.firstElementChild;
            nr.hidden = tr.hidden;
            tr.replaceWith(nr);
          }
        }
        if (j.found !== undefined) {
          var b = document.querySelectorAll('.ln-stats b');
          if (b.length === 4) { b[1].textContent = j.found; b[2].textContent = j.fuzzy; b[3].textContent = j.missing; }
        }
        if (done) done(j);
        toast(j.msg);
      })
      .catch(function () { toast('Could not save: is EPGarr still running?', true); });
  }
  if (form) {
    // Ticks: saved a moment after the last change.
    var keepTimer = null;
    form.addEventListener('change', function (e) {
      if (e.target.name !== 'keep' && e.target.id !== 'ln-all') return;
      clearTimeout(keepTimer);
      keepTimer = setTimeout(function () {
        var on = [];
        form.querySelectorAll('input[name="keep"]').forEach(function (b) { if (b.checked) on.push(b.value); });
        send({ action: 'keep', keep: on });
      }, 500);
    });
    // Your own channel numbers: saved when you leave the box or press Enter.
    form.addEventListener('change', function (e) {
      if (!e.target.classList.contains('ln-num')) return;
      send({ action: 'number', tvg: e.target.closest('tr').dataset.tvg, number: e.target.value.trim() });
    });
    form.addEventListener('keydown', function (e) {
      if (e.key === 'Enter' && e.target.classList.contains('ln-num')) { e.preventDefault(); e.target.blur(); }
    });
    // Confirm and Undo on a row.
    document.addEventListener('click', function (e) {
      var b = e.target.closest('button[form="ln-match"][name="pair"]');
      if (!b) return;
      e.preventDefault();
      b.disabled = true;
      send({ action: 'match', pair: b.value });
    });
  }

  // Match a channel by hand: search your guides' channels.
  var dlg = document.getElementById('ln-dlg');
  if (dlg) {
    var dq = document.getElementById('ln-dlg-q'), list = document.getElementById('ln-gc'), gnone = document.getElementById('ln-gc-none');
    var tvgBox = document.getElementById('ln-match-tvg'), seq = 0, timer = null;
    var search = function (fallback) {
      var my = ++seq;
      fetch('lineup/channels?q=' + encodeURIComponent(dq.value.trim()), { credentials: 'same-origin' })
        .then(function (r) { return r.json(); })
        .then(function (items) {
          if (my !== seq) return;
          if (!items.length && fallback) { dq.value = ''; search(false); return; }
          list.textContent = '';
          items.forEach(function (it) {
            var b = document.createElement('button');
            b.type = 'button';
            b.className = 'ln-gc-item';
            b.dataset.v = it.v;
            var s = document.createElement('strong'); s.textContent = it.name;
            var m = document.createElement('span'); m.className = 'muted'; m.textContent = it.guide + ' · ' + it.id;
            b.appendChild(s); b.appendChild(m);
            list.appendChild(b);
          });
          gnone.hidden = items.length > 0;
        });
    };
    dq.addEventListener('input', function () { clearTimeout(timer); timer = setTimeout(function () { search(false); }, 150); });
    dq.addEventListener('keydown', function (e) { if (e.key === 'Enter') e.preventDefault(); });
    var choose = function (target) {
      send({ action: 'match', tvg: tvgBox.value, target: target }, function () { dlg.close(); });
    };
    list.addEventListener('click', function (e) {
      var b = e.target.closest('.ln-gc-item');
      if (b) choose(b.dataset.v);
    });
    dlg.querySelector('button[value="none"]').addEventListener('click', function (e) { e.preventDefault(); choose('none'); });
    document.addEventListener('click', function (e) {
      var b = e.target.closest('[data-match]');
      if (!b) return;
      tvgBox.value = b.dataset.match;
      document.getElementById('ln-dlg-name').textContent = b.dataset.name;
      // Start with the channel's own name as the search.
      dq.value = b.dataset.name.replace(/-(TV|DT|LD|CD|LP)$/i, '');
      list.textContent = '';
      search(true);
      if (dlg.showModal) { dlg.showModal(); } else { dlg.setAttribute('open', ''); }
      dq.select();
    });
    dlg.querySelectorAll('[data-close]').forEach(function (c) { c.addEventListener('click', function () { dlg.close(); }); });
  }

  var busy = function (id, text) {
    var f = document.getElementById(id);
    if (f) f.addEventListener('submit', function () { var b = f.querySelector('.form-actions button'); b.disabled = true; b.textContent = text; });
  };
  busy('ln-find', 'Finding providers…');
  busy('ln-pick', 'Finding channels…');
})();
