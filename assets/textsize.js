/* EPGarr text size: the size chosen with the Aa slider in the menu (kept in this
   browser), applied before the page is drawn. Everything sized in rem follows it. */
(function () {
  try {
    var s = parseFloat(localStorage.getItem('epg-text-size'));
    if (s >= 0.8 && s <= 1.4 && s !== 1) document.documentElement.style.fontSize = (16 * s) + 'px';
  } catch (e) {}
})();
