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
