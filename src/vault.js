// Password-protected local vault. Everything the app needs to reach Telegram
// (session, storage channel, API keys) is kept in one file, encrypted with a
// key derived from the app password (scrypt + AES-256-GCM). Without the
// password the file is useless.
const crypto = require('crypto');
const fs = require('fs');

const SCRYPT = { N: 1 << 15, r: 8, p: 1, maxmem: 128 * 1024 * 1024 };

class Vault {
  constructor(file) {
    this.file = file;
    this.key = null;
    this.salt = null;
    this.data = null;
  }

  exists() {
    return fs.existsSync(this.file);
  }

  get unlocked() {
    return this.key !== null;
  }

  _derive(password, salt) {
    return crypto.scryptSync(password, salt, 32, SCRYPT);
  }

  create(password) {
    this.salt = crypto.randomBytes(16);
    this.key = this._derive(password, this.salt);
    this.data = {};
    this.save();
  }

  // Returns false when the password is wrong.
  unlock(password) {
    const raw = JSON.parse(fs.readFileSync(this.file, 'utf8'));
    const salt = Buffer.from(raw.salt, 'base64');
    const key = this._derive(password, salt);
    try {
      const decipher = crypto.createDecipheriv('aes-256-gcm', key, Buffer.from(raw.iv, 'base64'));
      decipher.setAuthTag(Buffer.from(raw.tag, 'base64'));
      const plain = Buffer.concat([
        decipher.update(Buffer.from(raw.data, 'base64')),
        decipher.final(),
      ]);
      this.data = JSON.parse(plain.toString('utf8'));
    } catch {
      return false;
    }
    this.salt = salt;
    this.key = key;
    return true;
  }

  lock() {
    this.key = null;
    this.data = null;
  }

  changePassword(oldPassword, newPassword) {
    const current = this._derive(oldPassword, this.salt);
    if (!crypto.timingSafeEqual(current, this.key)) return false;
    this.salt = crypto.randomBytes(16);
    this.key = this._derive(newPassword, this.salt);
    this.save();
    return true;
  }

  get(name) {
    return this.data ? this.data[name] : undefined;
  }

  set(values) {
    Object.assign(this.data, values);
    this.save();
  }

  save() {
    const iv = crypto.randomBytes(12);
    const cipher = crypto.createCipheriv('aes-256-gcm', this.key, iv);
    const enc = Buffer.concat([cipher.update(JSON.stringify(this.data), 'utf8'), cipher.final()]);
    const out = {
      v: 1,
      salt: this.salt.toString('base64'),
      iv: iv.toString('base64'),
      tag: cipher.getAuthTag().toString('base64'),
      data: enc.toString('base64'),
    };
    const tmp = this.file + '.tmp';
    fs.writeFileSync(tmp, JSON.stringify(out));
    fs.renameSync(tmp, this.file);
  }

  destroy() {
    this.lock();
    fs.rmSync(this.file, { force: true });
  }
}

module.exports = { Vault };
