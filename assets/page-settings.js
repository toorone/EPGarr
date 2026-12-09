/* EPGarr Settings page script. */
    (function () {
      var form = document.getElementById('settings-form');
      var tabs = form.querySelectorAll('.set-tabs a[data-tab]');
      var panels = form.querySelectorAll('.set-panel');
      function show(name) {
        var found = false;
        panels.forEach(function (p) { var on = p.id === name; p.hidden = !on; found = found || on; });
        if (!found) { return show(name === 'schedule' ? 'advanced' : 'artwork'); }
        tabs.forEach(function (t) { t.classList.toggle('active', t.dataset.tab === name); t.setAttribute('aria-current', t.dataset.tab === name ? 'page' : 'false'); });
        // On a narrow screen the tabs scroll sideways: keep the chosen one in view.
        var nav = form.querySelector('.set-tabs'), cur = form.querySelector('.set-tabs a.active');
        if (nav && cur && nav.scrollWidth > nav.clientWidth) { nav.scrollLeft = cur.offsetLeft - (nav.clientWidth - cur.offsetWidth) / 2; }
        try { localStorage.setItem('epg-settings-tab', name); } catch (e) {}
      }
      tabs.forEach(function (t) {
        t.addEventListener('click', function (e) { e.preventDefault(); show(t.dataset.tab); history.replaceState(null, '', '#' + t.dataset.tab); });
      });
      var start = location.hash.slice(1);
      if (!start) { try { start = localStorage.getItem('epg-settings-tab') || ''; } catch (e) {} }
      show(start || 'artwork');

      // The Save bar appears once a setting changes.
      var bar = document.getElementById('save-bar');
      var dirty = function (e) { if (e.target.form === form) { bar.hidden = false; } };
      form.addEventListener('input', dirty);
      form.addEventListener('change', dirty);
      document.getElementById('discard').addEventListener('click', function () { form.reset(); bar.hidden = true; });
      form.addEventListener('submit', function () { bar.hidden = true; });

      // Check now: is there a new version on GitHub?
      var upd = document.getElementById('upd-now'), updOut = document.getElementById('upd-result');
      upd.addEventListener('click', function () {
        upd.disabled = true;
        updOut.className = 'muted';
        updOut.textContent = 'Asking GitHub…';
        fetch('settings', { method: 'POST', credentials: 'same-origin', headers: { 'X-EPG-Live': '1' }, body: new URLSearchParams({ csrf: form.elements.csrf.value, action: 'check_update' }) })
          .then(function (r) { return r.json(); })
          .then(function (d) { updOut.textContent = d.error || d.message; updOut.className = d.error ? 'bad-text' : d.newer ? 'new-text' : 'ok-text'; })
          .catch(function () { updOut.textContent = 'Could not check. Reload the page and try again.'; updOut.className = 'bad-text'; })
          .then(function () { upd.disabled = false; });
      });

      // Users: "Change password" opens the small form for that user.
      document.addEventListener('click', function (e) {
        var b = e.target.closest('[data-pw]');
        if (!b) return;
        document.getElementById('user-pw-name').textContent = b.dataset.pw;
        document.getElementById('user-pw-user').value = b.dataset.pw;
        document.getElementById('user-pw').hidden = false;
        document.getElementById('upw1').focus();
      });
      document.getElementById('user-pw-cancel').addEventListener('click', function () { document.getElementById('user-pw').hidden = true; });

    })();
    