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

  var busy = function (id, text) {
    var f = document.getElementById(id);
    if (f) f.addEventListener('submit', function () { var b = f.querySelector('.form-actions button'); b.disabled = true; b.textContent = text; });
  };
  busy('ln-find', 'Finding providers…');
  busy('ln-pick', 'Finding channels…');
})();
