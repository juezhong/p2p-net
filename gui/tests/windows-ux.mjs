import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { after, before, test } from 'node:test';
import { preview } from 'vite';

const { chromium } = createRequire(import.meta.url)('playwright-core');
const creator = '10.77.0.5';
const assigned = '10.77.0.1';
const credential = 'p2pjoin1:AAAA';
const receipt = 'p2pack1:AQUBMDEyMzQ1NjdBQkNERUZHSA';
const stopped = {
  phase: 'stopped', message: null, engine_pid: null, engine_version: null,
  instance_id: null, event_seq: null, exit_code: null, stop_timeout: false, status: null,
};
let server, browser;
before(async () => {
  server = await preview({ preview: { host: '127.0.0.1', port: 0 } });
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
});
after(async () => {
  await browser?.close();
  server?.httpServer.close();
});

function configured(virtual_ip, role = 'creator', peers = []) {
  return { network_name: '我的网络', virtual_ip, role, peers, peer_count: peers.length,
    mtu: 1160, tun_name: 'p2pnet0' };
}

function member(ip, state = 'idle') {
  return { ip, label: null, state, unpersisted: false, last_failure: null, remote_left: null,
    actions: [state === 'connected' ? 'disconnect' : state === 'idle' ? 'reprime' : 'cancel_pairing'] };
}

function running(peers, reservations = [], event_seq = '1') {
  return { ...stopped, phase: 'running', instance_id: 'a'.repeat(32), event_seq,
    status: { engine_state: 'running', overview: 'connecting', peers, peer_total: peers.length,
      peer_connected: peers.filter(peer => peer.state === 'connected').length, reservations } };
}

async function desktop(context, config = null) {
  const page = await browser.newPage();
  page.setDefaultTimeout(3000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  context.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });
  const saved = {
    phase: config ? 'configured' : 'unconfigured', config, engine: stopped, version: 'test',
    data_dir: 'D:\\data', default_data_dir: 'D:\\data', data_dir_error: null, config_error: null,
    local_display_name: null, log_dir: 'logs', offline_reservations: [], reservations_error: null,
  };
  const calls = [];
  const handlers = {
    stop_network: () => stopped,
    start_network: () => running(saved.config.peers.map(peer => member(peer.ip)), saved.offline_reservations),
    get_app_state: () => saved,
    set_wizard_dirty: () => {},
    create_network({ address }) {
      saved.phase = 'configured';
      saved.config = configured(address || assigned);
      return saved;
    },
    preview_join: () => ({ inviter: creator, assigned }),
    join_network() {
      saved.phase = 'configured';
      saved.config = configured(assigned, 'joiner');
      return { snapshot: saved, receipt };
    },
    review_member_receipt: () => saved.offline_reservations[0].state,
    ack_member_receipt() {
      Object.assign(saved.offline_reservations[0], { state: 'acknowledged', epoch: '2' });
      return { offline: true, snapshot: saved, view: stopped, error: null, retryable: false };
    },
    reserve_member() {
      saved.offline_reservations.push({ assigned, inviter: creator, state: 'offered', session: 'idle',
        epoch: '1', owner: true, persisted: true, pending_broadcast: true });
      return { offline: true, snapshot: saved, view: stopped, credential, assigned, error: null, retryable: false };
    },
  };
  await page.exposeFunction('command', (name, args) => {
    calls.push([name, args]);
    if (!handlers[name]) errors.push(`未预期的命令: ${name}`);
    return handlers[name](args);
  });
  await page.addInitScript(() => {
    const listeners = new Map();
    window.__TAURI_INTERNALS__ = {
      transformCallback: callback => callback,
      invoke: async (name, args) => {
        if (name !== 'plugin:event|listen') return window.command(name, args);
        listeners.set(args.event, args.handler);
        return listeners.size;
      },
    };
    window.deliver = (event, payload) => listeners.get(event)({ payload });
    window.copies = [];
    Object.defineProperty(navigator, 'clipboard', { value: {
      writeText: async text => { window.copies.push(text); },
    } });
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}`);
  const action = id => page.locator(`[data-action="${id}"]`);
  return { page, saved, handlers, action,
    deliver: (event, payload) => page.evaluate(([name, data]) => window.deliver(name, data), [event, payload]),
    click: id => action(id).click(),
    field: id => page.locator(`[data-field="${id}"]`),
    requests: name => calls.filter(([command]) => command === name).map(([, args]) => args),
  };
}

test('首次创建默认 .1，保存后不自动启动，取消授权保留配置', async context => {
  const app = await desktop(context);
  await app.click('role-create');
  await app.click('complete-create');
  await app.page.getByText(`本机地址：${assigned}`).waitFor();
  assert.equal(app.requests('create_network')[0].address, '');
  assert.deepEqual(app.requests('start_network'), []);
  app.handlers.start_network = () => ({ ...stopped, phase: 'needs_admin' });
  app.handlers.dismiss_engine_notice = () => stopped;
  await app.click('invite-after-save');
  await app.click('dismiss-engine-notice');
  await app.action('start-network').waitFor();
  await app.page.reload();
  await app.page.getByText(assigned, { exact: true }).waitFor();
  assert.deepEqual(app.requests('reserve_member'), []);
});

for (const role of ['creator', 'joiner']) {
  test(`网络设置 ${role}：名称权限、备注和只读地址保存重载`, async context => {
    const address = role === 'creator' ? creator : assigned;
    const app = await desktop(context, configured(address, role, [{ ip: other, label: '电脑' }]));
    app.handlers.save_settings = ({ network_name, display_name, personal_note }) => {
      app.saved.config.network_name = network_name;
      app.saved.local_display_name = display_name;
      app.saved.personal_note = personal_note;
      return app.saved;
    };
    await app.click('open-edit');
    await app.page.getByText(`本机地址：${address}（只读）`).waitFor();
    assert.equal(await app.page.locator(`input[value="${address}"]`).count(), 0);
    assert.equal(await app.field('network-name').isEditable(), role === 'creator');
    if (role === 'creator') await app.field('network-name').fill('工作室');
    await app.field('local-display-name').fill('书房');
    await app.field('personal-note').fill('仅本机');
    await app.field('member-note').fill('备用设备');
    await app.click('save-edit');
    await app.action('start-network').waitFor();
    const name = role === 'creator' ? '工作室' : '我的网络';
    assert.deepEqual(app.requests('save_settings'), [{ network_name: name, display_name: '书房', personal_note: '仅本机' }]);
    await app.page.reload();
    await app.page.getByRole('heading', { name }).waitFor();
    await app.page.getByText('备用设备', { exact: true }).waitFor();
    await app.click('open-edit');
    assert.equal(await app.field('local-display-name').inputValue(), '书房');
    assert.equal(await app.field('personal-note').inputValue(), '仅本机');
    await app.page.getByText(`本机地址：${address}（只读）`).waitFor();
    await app.click('invitation-manager');
    await app.click('finish-add-member');
    await app.action('start-network').waitFor();
  });
}

async function inviteOne(context) {
  const app = await desktop(context);
  await app.click('role-create');
  await app.field('creator-ip').fill(creator);
  await app.click('complete-create');
  await app.page.getByText(`本机地址：${creator}`).waitFor();
  await app.click('finish-receipt');
  await app.click('open-edit');
  await app.click('invitation-manager');
  await app.click('select-new-reservation');
  await app.field('requested-ip').fill(creator);
  assert.ok(await app.action('reserve-new').isDisabled());
  await app.field('requested-ip').fill(assigned);
  await app.click('reserve-new');
  await app.click('copy-output');
  assert.deepEqual(app.requests('reserve_member'), [{ mode: `at:${assigned}` }]);
  assert.deepEqual(await app.page.evaluate(() => window.copies), [credential]);
  return app;
}

async function reopen(app) {
  await app.click('open-edit');
  await app.click('invitation-manager');
  await app.click('select-reservation');
}

test('.5 创建冲突改选 .1，加入复制、核对返回和稍后重开，接收一次后再开', async context => {
  const app = await inviteOne(context);
  await app.click('credential-sent');
  const guest = await desktop(context);
  await guest.click('role-join');
  await guest.field('credential').fill(receipt);
  assert.ok(await guest.action('complete-join').isDisabled());
  await guest.field('credential').fill(await app.page.evaluate(() => window.copies[0]));
  await guest.page.getByText(`邀请方：${creator} · 分配给本机：${assigned}`, { exact: false }).waitFor();
  assert.deepEqual(guest.requests('join_network'), []);
  await guest.click('complete-join');
  await guest.click('copy-join-receipt');
  await guest.page.locator('[data-notice]').waitFor();
  await guest.page.locator('[data-notice]').waitFor({ state: 'detached', timeout: 5000 });
  await guest.click('copy-join-receipt');
  await guest.click('finish-receipt');
  await guest.click('copy-join-receipt');
  const copies = await guest.page.evaluate(() => window.copies);
  assert.deepEqual(copies, [receipt, receipt, receipt]);
  assert.deepEqual(app.requests('review_member_receipt'), []);
  await app.field('receipt-input').fill(credential);
  assert.ok(await app.action('review-receipt').isDisabled());
  await app.field('receipt-input').fill(copies[0]);
  await app.click('invitation-manager');
  await app.action('select-reservation').getByText(/待核对/).waitFor();
  await app.click('select-reservation');
  await app.page.getByText(receipt, { exact: true }).waitFor();
  await app.click('finish-add-member');
  await reopen(app);
  await app.page.getByText(receipt, { exact: true }).waitFor();
  assert.deepEqual(app.requests('ack_member_receipt'), []);
  await app.click('accept-receipt');
  await app.page.getByText('现在发连接邀请吗？').waitFor();
  await app.click('invitation-manager');
  await app.action('select-reservation').getByText(/已接收/).waitFor();
  await app.click('select-reservation');
  await app.click('finish-add-member');
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  await reopen(app);
  assert.ok(await app.action('create-connection-invite').isEnabled());
  assert.deepEqual(app.requests('ack_member_receipt'), [{ receipt, reservation: assigned }]);
  assert.deepEqual(app.requests('create_member_invite'), []);
  assert.equal(app.requests('reserve_member').length, 1);
});

test('在线接收后立即发一次邀请，首次成员交换应答、连接和确认退出', async context => {
  const app = await inviteOne(context);
  await app.click('finish-add-member');
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  await app.click('open-edit');
  await app.click('invitation-manager');
  const reservations = app.saved.offline_reservations;
  app.handlers.ack_member_receipt = () => {
    Object.assign(reservations[0], { state: 'acknowledged', epoch: '2' });
    return { offline: false, view: running([], reservations, '2'), error: null };
  };
  app.handlers.create_member_invite = () => {
    reservations[0].session = 'pairing';
    return { view: running([], reservations, '3'), error: null };
  };
  await app.field('exchange').fill(receipt);
  await app.click('accept-receipt');
  await app.page.getByText('现在发连接邀请吗？').waitFor();
  assert.deepEqual(app.requests('create_member_invite'), []);
  await app.click('create-connection-invite');
  await sendPrompt(app, assigned, '4');
  await app.field('reply-input').waitFor();
  assert.deepEqual(app.requests('ack_member_receipt'), [{ receipt, reservation: assigned }]);
  assert.deepEqual(app.requests('create_member_invite'), [{ peer: assigned }]);
  const guest = await desktop(context, configured(assigned, 'joiner'));
  const reply = envelope(assigned, 'REP');
  guest.handlers.join_member_invite = async () => {
    await guest.deliver('engine-event', { instance_id: 'a'.repeat(32), seq: '2',
      event: { PairingPrompt: { peer: creator, kind: 'reply', text: reply } } });
    return { view: running([], [], '2'), error: null };
  };
  await guest.click('start-network');
  await guest.click('add-member');
  await guest.field('exchange').fill(await app.page.evaluate(() => window.copies.at(-1)));
  await guest.click('generate-reply');
  await guest.click('copy-output');
  await guest.click('reply-sent');
  await guest.page.getByRole('heading', { name: '等待对方确认…' }).waitFor();
  await app.field('reply-input').fill(await guest.page.evaluate(() => window.copies[0]));
  app.handlers.submit_member_reply = () => ({ view: running([], reservations, '5'), error: null });
  await app.click('submit-reply');
  await app.page.getByRole('heading', { name: '等待对方确认…' }).waitFor();
  assert.deepEqual(app.requests('submit_member_reply'), [{ peer: assigned, reply }]);
  for (const [client, peer, seq] of [[app, assigned, '6'], [guest, creator, '3']]) {
    const view = running([member(peer, 'connected')], [], seq);
    client.handlers.refresh_engine_status = () => view;
    await client.deliver('engine-event', { instance_id: view.instance_id, seq,
      event: { PeerState: { peer, state: 'connected' } } });
    await client.page.locator(`[data-peer-row="${peer}"]`).getByText('断开', { exact: true }).waitFor();
  }
  const close = () => app.deliver('close-confirm-requested', {
    kind: 'engine', title: '退出应用？', message: '将停止网络',
  });
  app.handlers.confirm_close = () => {};
  await close();
  await app.click('close-confirm-no');
  assert.deepEqual(app.requests('confirm_close'), []);
  await close();
  await app.click('close-confirm-yes');
  assert.equal(app.requests('confirm_close').length, 1);
});

const other = '10.77.0.3';
for (const command of ['reserve_member', 'join_member_invite']) {
  test(`${command} 未返回时可停止，迟到结果不重开向导`, async context => {
    const app = await desktop(context, configured(creator));
    const pending = Promise.withResolvers();
    app.handlers[command] = () => pending.promise;
    await app.click('start-network');
    await app.click('open-edit');
    await app.click('invitation-manager');
    if (command === 'reserve_member') {
      await app.click('select-new-reservation');
      await app.click('reserve-new');
      await app.page.getByRole('heading', { name: '正在生成入网凭证…' }).waitFor();
    } else {
      await app.field('exchange').fill(envelope(assigned, 'INV'));
      await app.click('generate-reply');
    }
    await app.click('stop-network');
    await app.click('stop-confirm-yes');
    await app.action('start-network').waitFor();
    assert.equal(app.requests(command).length, 1);
    pending.resolve({ view: running([]), error: null });
    await app.click('open-edit');
    await app.action('save-edit').waitFor();
  });
}

async function waiting(context) {
  const app = await desktop(context, configured(creator, 'creator', [
    { ip: assigned, label: '电脑' }, { ip: other, label: '笔记本' },
  ]));
  const row = ip => app.page.locator(`[data-peer-row="${ip}"]`);
  await row(assigned).getByText('电脑').waitFor();
  const peers = [member(assigned), member(other, 'pairing')];
  app.handlers.start_network = () => running(peers);
  const pending = Promise.withResolvers();
  app.handlers.create_member_invite = () => pending.promise;
  app.handlers.cancel_member_pairing = () => ({ view: running(peers, [], '3'), error: null });
  await app.click('start-network');
  await row(assigned).getByText('连接', { exact: true }).click();
  await app.action('cancel-add-member').waitFor();
  return { ...app, row, pending };
}

test('邀请未返回仍能确认停止网络，保留成员', async context => {
  const app = await waiting(context);
  assert.equal(await app.action('stop-network').count(), 1);
  await app.click('stop-network');
  await app.click('stop-confirm-yes');
  await app.action('start-network').waitFor();
  await app.row(other).getByText('笔记本').waitFor();
  assert.equal(app.requests('stop_network').length, 1);
  app.pending.resolve({ view: running([]), error: null });
});

function envelope(ip, kind) {
  return 'p2pnet1:' + btoa(JSON.stringify({ ip, sdk: `P2PR-${kind}2-abc` }));
}

async function sendPrompt(app, peer, seq) {
  await app.deliver('engine-event', { instance_id: 'a'.repeat(32), seq,
    event: { PairingPrompt: { peer, kind: 'invite', text: envelope(creator, 'INV') } } });
  await app.click('copy-output');
  await app.click('invite-sent');
}

test('已有成员生成邀请未返回仍能取消，另一成员继续等待，原址重试并纠正误贴', async context => {
  const app = await waiting(context);
  assert.ok(await app.action('cancel-add-member').isEnabled());
  await app.click('cancel-add-member');
  await app.row(assigned).getByText('连接', { exact: true }).waitFor();
  await app.row(other).getByText('取消', { exact: true }).waitFor();
  assert.deepEqual(app.requests('cancel_member_pairing'), [{ peer: assigned }]);
  assert.deepEqual(app.requests('reserve_member'), []);
  const waitingPeer = member(other, 'pairing');
  const pairing = running([member(assigned, 'pairing'), waitingPeer], [], '4');
  app.handlers.create_member_invite = () => ({ view: pairing, error: null });
  await app.row(assigned).getByText('连接', { exact: true }).click();
  await sendPrompt(app, assigned, '5');
  app.pending.resolve({ view: pairing, error: { code: 'old', message_zh: '过期错误' } });
  await app.field('reply-input').fill(envelope(other, 'REP'));
  assert.ok(await app.action('submit-reply').isDisabled());
  const reply = envelope(assigned, 'REP');
  await app.field('reply-input').fill(reply);
  app.handlers.submit_member_reply = () => ({ view: pairing, error: null });
  await app.click('submit-reply');
  await app.page.getByRole('heading', { name: '等待对方确认…' }).waitFor();
  const connected = running([member(assigned, 'connected'), waitingPeer], [], '6');
  app.handlers.refresh_engine_status = () => connected;
  await app.deliver('engine-event', { instance_id: connected.instance_id, seq: '6',
    event: { PeerState: { peer: assigned, state: 'connected' } } });
  await app.row(assigned).getByText('断开', { exact: true }).waitFor();
  await app.row(other).getByText('取消', { exact: true }).waitFor();
  assert.deepEqual(app.requests('create_member_invite'), [{ peer: assigned }, { peer: assigned }]);
  assert.deepEqual(app.requests('submit_member_reply'), [{ peer: assigned, reply }]);
  assert.equal(await app.page.getByText('过期错误').count(), 0);
});
