// A page inside Zrzur talks to the app through this. Written by us; it speaks the same
// message shape as Discord's Embedded App SDK and contains none of its code.
export class RoomApp {
  #on = new Map(); #wait = new Map(); #host = window.parent; #ready; #done;
  /** @param {string} clientId the bot's id */
  constructor(clientId) {
    const q = new URLSearchParams(location.search);
    this.clientId = clientId; this.instanceId = q.get('instance_id'); this.channelId = q.get('channel_id');
    this.language = q.get('lang') || 'en'; this.user = null; this.launchToken = null; this.participants = [];
    this.inside = !!q.get('frame_id') && this.#host !== window;
    this.#ready = new Promise(r => (this.#done = r));
    addEventListener('message', e => { if (e.source === this.#host && e.origin === location.origin) this.#hear(e.data); });
    if (this.inside) this.#send(0, { v: 1, encoding: 'json', client_id: clientId, frame_id: q.get('frame_id'), sdk_version: 'zrzur-0.1' });
  }
  ready() { return this.#ready; }
  /** 'participants' | 'layout' | 'language' */
  on(what, f) { (this.#on.get(what) ?? this.#on.set(what, new Set()).get(what)).add(f); return () => this.#on.get(what)?.delete(f); }
  /** Zrzur asks the person first. */
  async openLink(url) { return (await this.command('OPEN_EXTERNAL_LINK', { url })).opened === true; }
  leave() { this.#send(2, { code: 1000, message: '' }); }
  command(cmd, args = {}, evt) {
    const nonce = crypto.randomUUID();
    this.#send(1, { cmd, args, evt, nonce });
    return new Promise((ok, no) => this.#wait.set(nonce, { ok, no }));
  }
  #send(op, data) { this.#host.postMessage([op, data], location.origin); }
  #tell(what, v) { this.#on.get(what)?.forEach(f => f(v)); }
  #hear(m) {
    if (!Array.isArray(m) || m[0] !== 1) return;
    const { cmd, evt, data, nonce } = m[1];
    if (cmd !== 'DISPATCH') {
      const w = this.#wait.get(nonce); this.#wait.delete(nonce);
      return evt === 'ERROR' ? w?.no(Object.assign(new Error(data.message), { code: data.code })) : w?.ok(data);
    }
    if (evt === 'READY') {
      const z = data.zrzur ?? {};
      this.user = { id: data.user?.id, name: data.user?.username }; this.launchToken = z.launch_token; this.language = z.language ?? this.language; this.participants = z.participants ?? [];
      for (const e of ['ACTIVITY_INSTANCE_PARTICIPANTS_UPDATE', 'ACTIVITY_LAYOUT_MODE_UPDATE', 'ZRZUR_LANGUAGE_UPDATE']) this.command('SUBSCRIBE', {}, e).catch(() => {});
      this.#done(this);
    } else if (evt === 'ACTIVITY_INSTANCE_PARTICIPANTS_UPDATE') this.#tell('participants', (this.participants = data.participants));
    else if (evt === 'ACTIVITY_LAYOUT_MODE_UPDATE') this.#tell('layout', data.layout_mode);
    else if (evt === 'ZRZUR_LANGUAGE_UPDATE') this.#tell('language', (this.language = data.language));
  }
}
