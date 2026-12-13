// Make the one scrambled line for the online key file (skystash.json).
//
//   node scramble-key.js <apiId> <apiHash>
//
// Paste the printed line (and nothing else) into skystash.json in the repo,
// then commit. Every copy of the app unscrambles it with config.KEY_SCRAMBLE,
// so this script must use the SAME secret the app has. It reads that secret
// from src/secrets.js (through src/config.js), so run it from the app folder.

const path = require('path');
const config = require(path.join(__dirname, 'src', 'config.js'));

const apiId = Number(process.argv[2]);
const apiHash = String(process.argv[3] || '').toLowerCase();

if (!apiId || !/^[a-f0-9]{32}$/.test(apiHash)) {
  console.error('Usage: node scramble-key.js <apiId> <apiHash>');
  console.error('  apiId   : a number, e.g. 1234567');
  console.error('  apiHash : 32 hex characters');
  process.exit(1);
}

const secret = config.KEY_SCRAMBLE;
if (!secret) {
  console.error('config.KEY_SCRAMBLE is empty — nothing to scramble with.');
  process.exit(1);
}

const mask = Buffer.from(secret, 'base64');
const plain = Buffer.from(JSON.stringify({ apiId, apiHash }), 'utf8');
const out = Buffer.from(plain.map((b, i) => b ^ mask[i % mask.length] ^ ((i * 37 + 11) & 255)));
console.log(out.toString('base64'));
