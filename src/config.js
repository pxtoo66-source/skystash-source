// The app's Telegram API keys (from https://my.telegram.org, "API development
// tools"). One pair identifies this app for all of its users.
//
// They are stored scrambled so they are not readable at a glance or found by
// a text search of the installed files. This is not real secrecy: anyone
// determined can recover keys from an app they have a copy of.
//
// To change them: node make-config.js <appDir> <apiId> <apiHash>, or set
// both parts below to '' and the app asks each user for keys at first run.
// The key material itself lives in src/secrets.js, which is kept out of the
// repository. Without that file the app asks each user for keys at first run.
let S = {};
try { S = require('./secrets'); } catch {}
const P = Array.isArray(S.P) && S.P.length === 3 ? S.P : ['', '', ''];

function read() {
  if (!P[1]) return [0, ''];
  try {
    const mask = Buffer.concat([Buffer.from(P[0], 'base64'), Buffer.from(P[2], 'base64')]);
    const mixed = Buffer.from(P[1], 'base64');
    const plain = Buffer.from(mixed.map((b, i) => b ^ mask[i % mask.length] ^ ((i * 31 + 7) & 255)));
    return JSON.parse(plain.toString());
  } catch {
    return [0, ''];
  }
}

module.exports = {
  get API_ID() { return read()[0]; },
  get API_HASH() { return read()[1]; },
  // sha256 of the owner's phone digits. Only that account sees the key editor.
  // Set with: node make-config.js <appDir> <apiId> <apiHash> <ownerPhone>
  OWNER_PHONE_HASH: '',
  // Optional: a URL to a file holding ONE scrambled line that unscrambles to
  // {"apiId":123,"apiHash":"..."}. The app checks it at startup. Change that one
  // file to switch the key for every copy at once. Empty = each copy just uses
  // the key built into it. The file shows only gibberish, so the live key is not
  // readable at a glance; this is not real secrecy (anyone determined can recover
  // it from an app they have a copy of). Make a new scrambled line with:
  // node scramble-key.js <apiId> <apiHash>
  KEY_URL: 'https://raw.githubusercontent.com/pxtoo66-source/skystash/main/skystash.json',
  // Secret used to unscramble the KEY_URL line (from src/secrets.js).
  KEY_SCRAMBLE: S.KEY_SCRAMBLE || '',
};
