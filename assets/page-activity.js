/* EPGarr Activity page script. */
    (function () {
      var data = window.EPG_ACTIVITY;
      var supported = !!window.EPG_SUPPORTED;
      var $ = function (id) { return document.getElementById(id); };
      var nf = new Intl.NumberFormat();
      var labels = { running: 'Running', paused: 'Paused', idle: 'Idle', finished: 'Finished', failed: 'Stopped with an error' };
      function dur(s) {
        if (s == null) return '–';
        if (s < 90) return Math.max(1, Math.round(s)) + ' s';
        if (s < 5400) return Math.round(s / 60) + ' min';
        return (s / 3600).toFixed(1) + ' h';
      }
      function ago(t, now) {
        if (!t) return '';
        var d = Math.max(0, now - t);
        return 'updated ' + (d < 60 ? d + ' s' : d < 3600 ? Math.round(d / 60) + ' min' : (d / 3600).toFixed(1) + ' h') + ' ago';
      }
      function render(d) {
        var state = supported ? d.state : 'unavailable';
        var st = $('act-state');
        st.textContent = supported ? (labels[state] || state) : 'Not available yet';
        st.className = 'act-state s-' + state;
        $('act-msg').textContent = d.message || (state === 'idle' ? 'Nothing is running. Press Start to look up the remaining titles.' : '');
        $('f-start').hidden = state === 'running';
        $('f-pause').hidden = state !== 'running';
        $('act-bar').style.width = Math.min(100, d.percent) + '%';
        $('act-done').textContent = nf.format(d.done);
        $('act-titles').textContent = nf.format(d.titles);
        $('act-pct').textContent = d.percent;
        $('act-rate').textContent = state === 'running' && d.rate > 0 ? d.rate : '–';
        $('act-eta').textContent = state === 'running' && d.eta_secs > 0 ? '~' + dur(d.eta_secs) : '–';
        $('act-updated').textContent = ago(d.updated, d.now);
        $('c-cached').textContent = nf.format(d.cached);
        $('c-matched').textContent = nf.format(d.matched);
        $('c-notfound').textContent = nf.format(d.not_found);
        $('c-pending').textContent = nf.format(d.pending);
        $('c-tvmaze').textContent = nf.format(d.tvmaze || 0);
        $('c-sports').textContent = nf.format(d.sports || 0);
        var sp = d.sports_total ? Math.round(d.sports_done * 1000 / d.sports_total) / 10 : 0;
        $('act-sports').hidden = !d.sports_on || !d.sports_total;
        $('sp-bar').style.width = sp + '%';
        $('sp-done').textContent = nf.format(d.sports_done || 0);
        $('sp-total').textContent = nf.format(d.sports_total || 0);
        $('sp-pct').textContent = sp;
        $('sp-found').textContent = nf.format(d.sports_found || 0);
        $('sp-msg').textContent = d.sports_message || (d.sports_done < d.sports_total ? 'waiting for the background lookups' : 'all looked up');
        $('c-skipped').textContent = nf.format(d.skipped);

        services(d.services);

        var box = $('act-recent');
        var sig = JSON.stringify(d.recent);
        if (d.recent.length && box.dataset.sig !== sig) {
          box.dataset.sig = sig;
          box.textContent = '';
          d.recent.forEach(function (r) {
            var el = document.createElement('div');
            el.className = 'act-title' + (r.found ? '' : ' miss');
            var img = document.createElement(r.found && r.poster ? 'img' : 'div');
            img.className = 'act-poster';
            if (r.found && r.poster) { img.src = r.poster; img.alt = ''; img.loading = 'lazy'; }
            var t = document.createElement('div');
            t.className = 'act-t';
            t.textContent = r.title;
            var m = document.createElement('div');
            m.className = 'act-m';
            m.textContent = r.found ? [r.year, r.rating].filter(Boolean).join(' · ') || 'matched' : 'no match';
            el.title = r.found && r.tmdb_name ? 'TMDB: ' + r.tmdb_name : r.title;
            el.appendChild(img); el.appendChild(t); el.appendChild(m);
            box.appendChild(el);
          });
        }

        var log = $('act-log');
        var atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 30;
        var text = d.log || 'No log yet.';
        if (shownLog !== text) { shownLog = text; paintLog(log, text); }
        if (atEnd) log.scrollTop = log.scrollHeight;

        var busy = d.build_running || d.job !== '';
        $('act-build-text').textContent = d.build_running ? 'A guide build is running now.' : (d.job ? d.job + ' is running.' : 'No guide build is running.');
        $('act-build-cancel').hidden = !busy;
        $('act-build-start').hidden = busy;
        document.querySelectorAll('.act-gbuild button').forEach(function (b) { if (!b.dataset.off) { b.dataset.off = b.disabled ? '1' : '0'; } b.disabled = busy || b.dataset.off === '1'; });
      }
      // ---------- the log, colour coded line by line
      var shownLog = null;
      // What a line is about decides its colour: errors red, warnings orange, finished green,
      // started blue, a build's heading bold; the time is dimmed and service names stand out.
      function lineKind(s) {
        var l = s.toLowerCase();
        if (/^warning\b/.test(l)) return 'warn';
        if (/^(error|fatal)\b|\berror:|\bfailed\b|\bpanicked\b|ended with exit code [1-9]|ended by the system/.test(l)) return 'err';
        if (/^warning\b|\bwarning:|\bcancel|\bstopping\b|\bcut short\b|request limit|\bpaus|\bretr(y|ied)\b|\bunavailable\b/.test(l)) return 'warn';
        if (/^===.*===$/.test(s)) return 'head';
        if (/^■|\bfinished\b|^wrote |\bsaved\b|^removed the old/.test(l)) return 'ok';
        if (/^▶|\bstarted\b|^building |^fetching |^resuming /.test(l)) return 'start';
        return '';
      }
      var TIME = /^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)(\s+)/;
      var TAG = /^(\[[^\]]{1,60}\] )/;
      var SERVICE = /^((?:TMDB|TVmaze|TheSportsDB|IMDb|tv-logos|iptv-org|Background lookups)\b:?)/;
      function span(cls, t) { var s = document.createElement('span'); s.className = cls; s.textContent = t; return s; }
      function paintLog(box, text) {
        var frag = document.createDocumentFragment();
        text.replace(/\n$/, '').split('\n').forEach(function (line, i) {
          var row = document.createElement('span');
          var rest = line, m;
          if ((m = TIME.exec(rest))) { row.appendChild(span('lg-time', m[1])); row.appendChild(document.createTextNode(m[2])); rest = rest.slice(m[0].length); }
          if ((m = TAG.exec(rest))) { row.appendChild(span('lg-tag', m[1])); rest = rest.slice(m[0].length); }
          var kind = lineKind(rest);
          row.className = 'lg' + (kind ? ' lg-' + kind : '');
          if (kind !== 'err' && kind !== 'warn' && (m = SERVICE.exec(rest))) { row.appendChild(span('lg-svc', m[1])); rest = rest.slice(m[0].length); }
          row.appendChild(document.createTextNode(rest));
          if (i) frag.appendChild(document.createTextNode('\n'));
          frag.appendChild(row);
        });
        box.textContent = '';
        box.appendChild(frag);
      }
      // ---------- found by service: the table, and the titles behind it
      var sv = { service: 'tmdb', found: '1', no: 0 };
      function cell(tr, v, cls) { var td = document.createElement('td'); td.className = cls === undefined ? 'num' : cls; td.textContent = v == null ? '–' : typeof v === 'number' ? nf.format(v) : v; tr.appendChild(td); return td; }
      function services(s) {
        if (!s) return;
        var hand = (s.by_hand || []).map(function (h) { return h.service + ' ' + nf.format(h.n); }).join(', ');
        $('sv-hint').textContent = 'Left: titles looked up on each service. Right: programmes in your guides (' + nf.format(s.programmes) + ' in all) that got something from it, as of each guide\u2019s last build.'
          + (s.complete ? '' : ' Build all guides once to fill in the numbers shown as \u2013 for your sources.') + (hand ? ' Set by you: ' + hand + '.' : '');
        var body = $('sv-rows'), sig = JSON.stringify(s.rows);
        if (body.dataset.sig === sig) return;
        body.dataset.sig = sig;
        body.textContent = '';
        s.rows.filter(Boolean).forEach(function (r) {
          var tr = document.createElement('tr');
          cell(tr, r.name, '').style.fontWeight = '600';
          cell(tr, r.asked);
          var f = cell(tr, r.found);
          if (r.asked && r.found != null && r.id !== 'hand') { var p = document.createElement('span'); p.className = 'muted'; p.textContent = ' ' + Math.round(r.found * 100 / r.asked) + '%'; f.appendChild(p); }
          [r.missing, r.waiting, r.posters, r.ratings, r.stars, r.descs].forEach(function (v) { cell(tr, v); });
          body.appendChild(tr);
        });
      }
      function browse() {
        var no = ++sv.no, out = $('sv-list');
        fetch('api/found?service=' + sv.service + '&found=' + sv.found + '&q=' + encodeURIComponent($('sv-q').value.trim()), { credentials: 'same-origin', cache: 'no-store', headers: { 'X-EPG-Live': '1' } })
          .then(function (r) { return r.json(); })
          .then(function (j) {
            if (no !== sv.no) return;
            out.textContent = '';
            if (j.error) { $('sv-msg').textContent = j.error; return; }
            $('sv-msg').textContent = !j.total ? 'No titles.' : nf.format(j.total) + ' title' + (j.total === 1 ? '' : 's') + (j.items.length < j.total ? '; the first ' + j.items.length + ' are shown. Type to filter.' : '.');
            j.items.forEach(function (t) {
              var el = document.createElement('div');
              el.className = 'sv-item';
              var pic = document.createElement(t.poster ? 'img' : 'div');
              pic.className = 'sv-pic';
              if (t.poster) { pic.src = t.poster; pic.alt = ''; pic.loading = 'lazy'; pic.referrerPolicy = 'no-referrer'; }
              var tx = document.createElement('div'), a = document.createElement('strong'), b = document.createElement('span');
              a.textContent = t.title;
              b.className = 'muted';
              b.textContent = [t.name.toLowerCase() !== t.title.toLowerCase() ? t.name : '', t.note].filter(Boolean).join(' \u00b7 ');
              tx.appendChild(a); tx.appendChild(b);
              el.title = t.title;
              el.appendChild(pic); el.appendChild(tx);
              out.appendChild(el);
            });
          })
          .catch(function () { if (no === sv.no) $('sv-msg').textContent = 'The list could not be loaded.'; });
      }
      var svTabs = [['tmdb', 'TMDB'], ['tvmaze', 'TVmaze'], ['sportsdb', 'TheSportsDB'], ['imdb', 'IMDb']];
      // Schedules Direct: only with a guide made from it.
      if (data && data.services && (data.services.rows || []).some(function (r) { return r && r.id === 'sd'; })) svTabs.push(['sd', 'Schedules Direct']);
      svTabs.push(['hand', 'Set by you']);
      svTabs.forEach(function (t, i) {
        var b = document.createElement('button');
        b.type = 'button';
        b.textContent = t[1];
        b.className = i ? '' : 'on';
        b.setAttribute('role', 'tab');
        b.setAttribute('aria-selected', i ? 'false' : 'true');
        b.addEventListener('click', function () {
          sv.service = t[0];
          $('sv-tabs').querySelectorAll('button').forEach(function (o) { o.classList.toggle('on', o === b); o.setAttribute('aria-selected', o === b ? 'true' : 'false'); });
          $('sv-kind').hidden = t[0] === 'hand';
          if (t[0] === 'hand') pick('1');
          browse();
        });
        $('sv-tabs').appendChild(b);
      });
      function pick(f) { sv.found = f; $('sv-kind').querySelectorAll('button').forEach(function (o) { o.classList.toggle('on', o.dataset.f === f); }); }
      $('sv-kind').querySelectorAll('button').forEach(function (b) { b.addEventListener('click', function () { pick(b.dataset.f); browse(); }); });
      var svWait = 0;
      $('sv-q').addEventListener('input', function () { clearTimeout(svWait); svWait = setTimeout(browse, 300); });
      browse();

      render(data);
      // Lookups | Builds | Log: one shows at a time; the choice is in the address (#log).
      var tabs = document.querySelectorAll('[data-act-tab]');
      function showTab(id) {
        if (!document.querySelector('[data-act-tab="' + id + '"]')) id = 'lookups';
        tabs.forEach(function (a) { var on = a.dataset.actTab === id; a.classList.toggle('active', on); if (on) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current'); });
        document.querySelectorAll('[data-act-panel]').forEach(function (p) { p.hidden = p.dataset.actPanel !== id; });
        if (id === 'log') $('act-log').scrollTop = $('act-log').scrollHeight;
      }
      tabs.forEach(function (a) {
        a.addEventListener('click', function (e) { e.preventDefault(); history.replaceState(null, '', '#' + a.dataset.actTab); showTab(a.dataset.actTab); });
      });
      showTab(location.hash.slice(1));
      window.addEventListener('hashchange', function () { showTab(location.hash.slice(1)); });
      $('act-log').scrollTop = $('act-log').scrollHeight;
      // live.js passes on what the server sends; "updated x ago" counts up in between.
      var got = Date.now();
      window.addEventListener('epg-activity', function (e) { data = e.detail; got = Date.now(); render(data); });
      setInterval(function () {
        if (!document.hidden) $('act-updated').textContent = ago(data.updated, data.now + Math.round((Date.now() - got) / 1000));
      }, 5000);
    })();
    