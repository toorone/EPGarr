// Two-factor sign-in: security keys and passkeys (WebAuthn), and copying backup codes.
(function () {
  'use strict';
  var $ = function (id) { return document.getElementById(id); };

  function fromB64(s) {
    s = s.replace(/-/g, '+').replace(/_/g, '/');
    while (s.length % 4) s += '=';
    var bin = atob(s), out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out.buffer;
  }
  function toB64(buf) {
    var bytes = new Uint8Array(buf), s = '';
    for (var i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
    return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  }
  function post(fields) {
    var body = new URLSearchParams();
    Object.keys(fields).forEach(function (k) { body.append(k, fields[k]); });
    return fetch('api/passkey', { method: 'POST', body: body, credentials: 'same-origin' }).then(function (r) {
      return r.json().then(function (j) { if (!r.ok) throw new Error(j.error || 'Something went wrong.'); return j; });
    });
  }
  function why(e) {
    if (e && e.name === 'NotAllowedError') return 'Cancelled, or the key did not answer in time.';
    if (e && e.name === 'InvalidStateError') return 'That key is added already.';
    if (e && e.name === 'SecurityError') return 'This browser does not allow keys on this address (it needs https, or localhost).';
    return (e && e.message) || 'Something went wrong.';
  }
  var supported = !!(window.PublicKeyCredential && navigator.credentials);

  // Adding a key on the account page.
  var add = $('key-add');
  if (add) {
    var msg = $('key-msg');
    if (!supported) { add.disabled = true; msg.textContent = 'This browser cannot use security keys or passkeys.'; }
    add.addEventListener('click', function () {
      var csrf = add.dataset.csrf;
      add.disabled = true;
      msg.textContent = 'Touch your key, or follow what your browser asks…';
      post({ csrf: csrf, action: 'reg_begin' }).then(function (j) {
        var o = j.publicKey;
        o.challenge = fromB64(o.challenge);
        o.user.id = fromB64(o.user.id);
        o.excludeCredentials = (o.excludeCredentials || []).map(function (c) { return { type: c.type, id: fromB64(c.id) }; });
        return navigator.credentials.create({ publicKey: o });
      }).then(function (cred) {
        return post({
          csrf: csrf, action: 'reg_finish', name: $('key-name').value,
          clientDataJSON: toB64(cred.response.clientDataJSON),
          attestationObject: toB64(cred.response.attestationObject)
        });
      }).then(function () { location.reload(); })
        .catch(function (e) { msg.textContent = why(e); add.disabled = false; });
    });
  }

  // The second step at login.
  var use = $('mfa-key');
  if (use) {
    var m = $('mfa-key-msg');
    if (!supported) { use.disabled = true; m.textContent = 'This browser cannot use security keys or passkeys.'; }
    use.addEventListener('click', function () {
      var csrf = use.dataset.csrf;
      use.disabled = true;
      m.textContent = 'Touch your key, or follow what your browser asks…';
      post({ csrf: csrf, action: 'auth_begin' }).then(function (j) {
        var o = j.publicKey;
        o.challenge = fromB64(o.challenge);
        o.allowCredentials = (o.allowCredentials || []).map(function (c) { return { type: c.type, id: fromB64(c.id) }; });
        return navigator.credentials.get({ publicKey: o });
      }).then(function (a) {
        return post({
          csrf: csrf, action: 'auth_finish', next: use.dataset.next || '', id: toB64(a.rawId),
          clientDataJSON: toB64(a.response.clientDataJSON),
          authenticatorData: toB64(a.response.authenticatorData),
          signature: toB64(a.response.signature)
        });
      }).then(function (j) { location.href = j.next || './'; })
        .catch(function (e) { m.textContent = why(e); use.disabled = false; });
    });
  }

  // Copying the backup codes.
  var copy = $('codes-copy');
  if (copy) {
    copy.addEventListener('click', function () {
      navigator.clipboard.writeText(copy.dataset.codes).then(function () { copy.lastChild.textContent = 'Copied'; });
    });
  }
})();
