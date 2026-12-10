/* EPGarr menu: on touch screens (no hover), a tap on TV Guide opens its list
   (XML Lineup, Local Lineup) instead of going to the page. */
(function () {
  var touch = window.matchMedia('(hover: none), (max-width: 760px)');
  document.querySelectorAll('.nav-group').forEach(function (g) {
    var link = g.querySelector('a.item');
    var fly = g.querySelector('.nav-fly');
    if (!link || !fly) return;
    function close() { g.classList.remove('open'); link.setAttribute('aria-expanded', 'false'); }
    link.addEventListener('click', function (e) {
      if (!touch.matches) return;
      e.preventDefault();
      if (g.classList.contains('open')) { close(); return; }
      // Below the menu bar on phones (the bar scrolls sideways, so the list is placed by itself).
      var nav = g.closest('.nav');
      if (nav && window.matchMedia('(max-width: 760px)').matches) {
        fly.style.top = Math.round(nav.getBoundingClientRect().bottom + 6) + 'px';
      } else {
        fly.style.top = '';
      }
      g.classList.add('open');
      link.setAttribute('aria-expanded', 'true');
    });
    document.addEventListener('click', function (e) { if (!g.contains(e.target)) close(); });
    document.addEventListener('keydown', function (e) { if (e.key === 'Escape') close(); });
  });
})();

/* Text size: the Aa slider in the menu. 80% to 140%, kept in this browser. */
(function () {
  var box = document.querySelector('.nav-size');
  if (!box) return;
  var range = box.querySelector('input[type=range]');
  var out = box.querySelector('output');
  var reset = box.querySelector('.nav-size-reset');
  function apply(s, save) {
    s = Math.min(1.4, Math.max(0.8, Math.round(s * 20) / 20));
    document.documentElement.style.fontSize = s === 1 ? '' : (16 * s) + 'px';
    range.value = Math.round(s * 100);
    out.textContent = Math.round(s * 100) + '%';
    if (save) { try { if (s === 1) localStorage.removeItem('epg-text-size'); else localStorage.setItem('epg-text-size', String(s)); } catch (e) {} }
  }
  var start = 1;
  try { start = parseFloat(localStorage.getItem('epg-text-size')) || 1; } catch (e) {}
  apply(start, false);
  range.addEventListener('input', function () { apply(range.value / 100, true); });
  reset.addEventListener('click', function () { apply(1, true); });
  // On phones the menu is a row that scrolls sideways: place the panel under it.
  box.addEventListener('toggle', function () {
    var panel = box.querySelector('.nav-size-panel');
    var nav = box.closest('.nav');
    if (box.open && nav && window.matchMedia('(max-width: 760px)').matches) panel.style.top = Math.round(nav.getBoundingClientRect().bottom + 6) + 'px';
    else panel.style.top = '';
  });
  document.addEventListener('click', function (e) { if (box.open && !box.contains(e.target)) box.open = false; });
  document.addEventListener('keydown', function (e) { if (e.key === 'Escape') box.open = false; });
})();
