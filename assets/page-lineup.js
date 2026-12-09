// Local Lineup: tick all channels, and say that finding channels takes a moment.
(function () {
  'use strict';
  var all = document.getElementById('ln-all');
  if (all) {
    var boxes = function () { return document.querySelectorAll('#ln-form input[name="keep"]'); };
    var sync = function () {
      var b = boxes(), on = 0;
      for (var i = 0; i < b.length; i++) if (b[i].checked) on++;
      all.checked = on === b.length;
      all.indeterminate = on > 0 && on < b.length;
    };
    all.addEventListener('change', function () {
      var b = boxes();
      for (var i = 0; i < b.length; i++) b[i].checked = all.checked;
    });
    document.getElementById('ln-form').addEventListener('change', function (e) { if (e.target.name === 'keep') sync(); });
    sync();
  }
  var find = document.getElementById('ln-find');
  if (find) {
    find.addEventListener('submit', function () {
      var b = find.querySelector('button');
      b.disabled = true;
      b.textContent = 'Finding channels…';
    });
  }
})();
