/* EPGarr drop-downs: a menu in the app's own style in front of each <select>, with a
   filter for long lists. The <select> stays and holds the value (and works without this). */
(function () {
  var proto = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value');
  var openOne = null;

  function enhance(sel) {
    if (sel.dataset.pick || sel.multiple) return;
    sel.dataset.pick = '1';
    var box = document.createElement('div');
    box.className = 'pick';
    sel.parentNode.insertBefore(box, sel);
    box.appendChild(sel);
    sel.tabIndex = -1;
    sel.setAttribute('aria-hidden', 'true');
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'pick-btn';
    btn.setAttribute('aria-haspopup', 'listbox');
    btn.setAttribute('aria-expanded', 'false');
    var label = document.querySelector('label[for="' + sel.id + '"]');
    var name = document.createElement('span');
    btn.appendChild(name);
    btn.insertAdjacentHTML('beforeend', '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>');
    var menu = document.createElement('div');
    menu.className = 'pick-menu';
    menu.hidden = true;
    var filter = null;
    if (sel.options.length > 10) {
      filter = document.createElement('input');
      filter.type = 'text';
      filter.className = 'pick-filter';
      filter.placeholder = 'Type to filter';
      filter.autocomplete = 'off';
      filter.setAttribute('aria-label', 'Filter');
      // Not part of any form: never sent, never "unsaved".
      filter.setAttribute('form', 'pick-none');
      menu.appendChild(filter);
    }
    var list = document.createElement('div');
    list.className = 'pick-list';
    list.setAttribute('role', 'listbox');
    menu.appendChild(list);
    box.appendChild(btn);
    box.appendChild(menu);

    function show() {
      var o = sel.options[sel.selectedIndex];
      name.textContent = o ? o.text : '';
      btn.setAttribute('aria-label', (label ? label.textContent + ': ' : '') + name.textContent);
    }
    function fill() {
      var q = filter ? filter.value.trim().toLowerCase() : '';
      list.textContent = '';
      Array.prototype.forEach.call(sel.options, function (o) {
        if (q && o.text.toLowerCase().indexOf(q) < 0 && o.value.toLowerCase().indexOf(q) < 0) return;
        var b = document.createElement('button');
        b.type = 'button';
        b.className = 'pick-item' + (o.selected ? ' on' : '');
        b.setAttribute('role', 'option');
        b.setAttribute('aria-selected', o.selected ? 'true' : 'false');
        b.textContent = o.text;
        b.addEventListener('click', function () {
          var changed = !o.selected;
          proto.set.call(sel, o.value);
          show();
          close(true);
          if (changed) {
            sel.dispatchEvent(new Event('input', { bubbles: true }));
            sel.dispatchEvent(new Event('change', { bubbles: true }));
          }
        });
        list.appendChild(b);
      });
      if (!list.childNodes.length) {
        var none = document.createElement('p');
        none.className = 'hint';
        none.textContent = 'Nothing matches.';
        list.appendChild(none);
      }
    }
    function items() { return Array.prototype.slice.call(list.querySelectorAll('button')); }
    function close(focus) {
      menu.hidden = true;
      btn.setAttribute('aria-expanded', 'false');
      if (filter) filter.value = '';
      openOne = null;
      if (focus) btn.focus();
    }
    function open() {
      if (openOne) openOne(false);
      fill();
      menu.hidden = false;
      btn.setAttribute('aria-expanded', 'true');
      // Upwards when there is no room below.
      menu.classList.remove('up');
      if (menu.getBoundingClientRect().bottom > window.innerHeight - 8 && btn.getBoundingClientRect().top > menu.offsetHeight) menu.classList.add('up');
      var on = list.querySelector('.on');
      if (on) list.scrollTop = on.offsetTop - list.clientHeight / 2;
      (filter || on || items()[0] || btn).focus({ preventScroll: true });
      openOne = close;
    }
    btn.addEventListener('click', function (e) { e.stopPropagation(); if (menu.hidden) open(); else close(true); });
    btn.addEventListener('keydown', function (e) { if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); open(); } });
    menu.addEventListener('click', function (e) { e.stopPropagation(); });
    menu.addEventListener('keydown', function (e) {
      var l = items(), i = l.indexOf(document.activeElement);
      if (e.key === 'ArrowDown') { e.preventDefault(); if (l.length) l[Math.min(l.length - 1, i + 1)].focus(); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); if (i > 0) l[i - 1].focus(); else if (filter) filter.focus(); }
      else if (e.key === 'Enter' && document.activeElement === filter) { e.preventDefault(); if (l.length) l[0].click(); }
      else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(true); }
      else if (e.key === 'Tab') { close(false); }
    });
    if (filter) filter.addEventListener('input', function (e) { e.stopPropagation(); fill(); });
    if (filter) filter.addEventListener('change', function (e) { e.stopPropagation(); });
    sel.addEventListener('change', show);
    if (label) label.addEventListener('click', function (e) { e.preventDefault(); btn.focus(); });
    if (sel.form) sel.form.addEventListener('reset', function () { setTimeout(show, 0); });
    // Scripts set the value directly (the guide dialog): follow along.
    Object.defineProperty(sel, 'value', {
      get: function () { return proto.get.call(sel); },
      set: function (v) { proto.set.call(sel, v); show(); }
    });
    show();
  }
  document.addEventListener('click', function () { if (openOne) openOne(false); });
  document.querySelectorAll('main select').forEach(enhance);
  // For a <select> a page makes later (the TV Guide's genres).
  window.EPG_PICK = enhance;
})();
