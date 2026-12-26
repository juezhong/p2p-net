import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { after, before, test } from 'node:test';
import { preview } from 'vite';

const { chromium } = createRequire(import.meta.url)('playwright-core');
const creator = '10.77.0.5';
const assigned = '10.77.0.1';
const other = '10.77.0.3';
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
    window.__stoppedStatus = { phase: 'stopped', message: null, engine_pid: null, engine_version: null,
      instance_id: null, event_seq: null, exit_code: null, stop_timeout: false, status: null };
    window.__status = window.__stoppedStatus;
    window.copies = [];
    window.clipboardReads = 0;
    Object.defineProperty(navigator, 'clipboard', { value: {
      readText: async () => {
        window.clipboardReads++;
        if (window.clipboardInput === undefined) throw new DOMException('denied', 'NotAllowedError');
        return window.clipboardInput;
      },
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

test('运行中主控台分开提供邀请设备、粘贴连接和邀请管理，不主动读取剪贴板', async context => {
  const app = await desktop(context, configured(creator));
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  for (const id of ['invite-device', 'paste-connection', 'manage-invites']) {
    const button = app.action(id);
    assert.equal(await button.count(), 1, id);
    assert.ok(await button.isVisible(), id);
    assert.ok(await button.isEnabled(), id);
  }
  assert.equal(await app.page.evaluate(() => window.clipboardReads), 0);
  await app.click('invite-device');
  await app.page.getByRole('textbox', { name: /IP|地址/ }).waitFor();
  assert.ok((await app.field('requested-ip').getAttribute('placeholder')).startsWith(assigned + '（'));
  assert.deepEqual(app.requests('reserve_member'), []);
});

test('在线选址从低位填空，跳过 .1 成员和 .2 预留，不受 .254 影响', async context => {
  const peers = [assigned, '10.77.0.254'].map(ip => ({ ip, label: null }));
  const app = await desktop(context, configured(creator, 'creator', peers));
  const reserved = '10.77.0.2';
  app.handlers.start_network = () => running(peers.map(peer => member(peer.ip)), [{
    assigned: reserved, inviter: creator, state: 'offered', session: 'idle', epoch: '1',
    owner: true, persisted: true, pending_broadcast: false,
  }]);
  await app.click('start-network');
  await app.click('invite-device');
  const address = app.field('requested-ip');
  assert.ok((await address.getAttribute('placeholder')).startsWith('10.77.0.3（'));
  for (const ip of [creator, assigned, reserved, '10.77.0.254']) {
    await address.fill(ip);
    assert.ok(await app.action('reserve-new').isDisabled(), ip);
  }
  await address.fill('');
  assert.ok(await app.action('reserve-new').isEnabled());
  assert.deepEqual(app.requests('reserve_member'), []);
});

test('邀请管理只列本机邀请，设备页不把地址预留当作成员', async context => {
  const app = await desktop(context, configured(creator, 'creator', [{ ip: other, label: '笔记本' }]));
  const own = { assigned, inviter: creator, state: 'offered', session: 'idle', epoch: '1',
    owner: true, persisted: true, pending_broadcast: false };
  const remote = { ...own, assigned: '10.77.0.4', inviter: other, owner: false };
  app.handlers.start_network = () => running([member(other)], [own, remote]);
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  await app.page.locator(`[data-peer-row="${other}"]`).waitFor();
  assert.equal(await app.page.locator('[data-peer-row]').count(), 1);
  await app.click('manage-invites');
  await app.action('select-reservation').getByText(assigned, { exact: true }).waitFor();
  assert.ok(!(await app.page.locator('body').innerText()).includes(remote.assigned));
  assert.deepEqual(app.requests('reserve_member'), []);
});

test('质量只在已连接行展示，缺样与重连不沿用旧值，样本过期回到暂无数据', async context => {
  const app = await desktop(context, configured(creator, 'creator', [
    { ip: assigned, label: '电脑' }, { ip: other, label: '笔记本' },
  ]));
  let view = running([
    { ...member(assigned, 'connected'), rtt_ms: null }, member(other),
  ]);
  app.handlers.start_network = app.handlers.refresh_engine_status = () => view;
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  const row = ip => app.page.locator(`[data-peer-row="${ip}"]`);
  assert.match(await row(assigned).innerText(), /暂无数据/);
  assert.doesNotMatch(await row(assigned).innerText(), /差/);
  assert.doesNotMatch(await row(other).innerText(), /好|一般|差|暂无数据/);
  const sample = async (peer, rtt_ms, generation, seq) => {
    view = { ...view, event_seq: seq };
    await app.deliver('engine-event', { instance_id: view.instance_id, seq,
      event: { LinkStats: { peer, stats: { generation, rtt_ms } } } });
  };
  await sample(other, 380, 1, '2');
  assert.doesNotMatch(await row(other).innerText(), /差/);
  await sample(assigned, 380, 1, '3');
  await row(assigned).getByText('差', { exact: true }).waitFor();
  await sample(assigned, null, 1, '4');
  await row(assigned).getByText('暂无数据').waitFor();
  await sample(assigned, 130, 1, '5');
  await row(assigned).getByText('一般', { exact: true }).waitFor();
  view = running([member(assigned, 'reconnecting'), member(other)], [], '6');
  await app.deliver('engine-changed', view);
  assert.doesNotMatch(await row(assigned).innerText(), /好|一般|差|暂无数据/);
  view = running([member(assigned, 'connected'), member(other)], [], '7');
  await app.deliver('engine-changed', view);
  await row(assigned).getByText('暂无数据').waitFor();
  await sample(assigned, 12, 2, '8');
  await row(assigned).getByText('好', { exact: true }).waitFor();
  await row(assigned).getByText('暂无数据').waitFor({ timeout: 5000 });
  assert.doesNotMatch(await row(assigned).innerText(), /好|一般|差/);
});

test('加入后主控台不保留全局回执，设置可复制原回执，重载后不可恢复', async context => {
  const guest = await desktop(context);
  await guest.click('role-join');
  await guest.field('credential').fill(credential);
  await guest.click('complete-join');
  await guest.click('copy-join-receipt');
  await guest.click('finish-receipt');
  await guest.action('start-network').waitFor();
  assert.doesNotMatch(await guest.page.locator('body').innerText(), /回执/);
  assert.ok(!(await guest.page.locator('body').textContent()).includes(receipt));
  await guest.click('open-edit');
  await guest.page.getByText('我的加入回执', { exact: true }).click();
  const copy = guest.page.getByRole('button', { name: /复制.*回执/ });
  await copy.click();
  assert.deepEqual(await guest.page.evaluate(() => window.copies), [receipt, receipt]);
  assert.deepEqual(guest.requests('reserve_member'), []);
  await guest.page.reload();
  await guest.click('open-edit');
  assert.equal(await guest.action('copy-join-receipt').count(), 0);
  assert.ok(!(await guest.page.locator('body').textContent()).includes(receipt));
});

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
  assert.ok((await app.page.locator('.local-device').innerText()).includes(assigned));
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
  await app.click('invite-device');
  assert.ok((await app.field('requested-ip').getAttribute('placeholder')).startsWith(assigned + '（'));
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
  await app.click('manage-invites');
  await app.click('select-reservation');
}

async function reviewOnce(app) {
  assert.deepEqual(app.requests('review_member_receipt'), []);
  assert.deepEqual(app.requests('ack_member_receipt'), []);
  await app.page.getByRole('button', { name: '核对回执', exact: true }).click();
  await app.page.getByText('现在发连接邀请吗？').waitFor();
  const expected = [{ receipt, reservation: assigned }];
  assert.deepEqual(app.requests('review_member_receipt'), expected);
  assert.deepEqual(app.requests('ack_member_receipt'), expected);
  assert.deepEqual(app.requests('create_member_invite'), []);
}

async function inputAboveOutput(app, field, output) {
  const input = app.field(field);
  const result = app.page.getByTestId(output);
  await result.waitFor();
  const upper = await input.boundingBox();
  const lower = await result.boundingBox();
  assert.ok(upper && lower && upper.y + upper.height <= lower.y, `${field} 应位于 ${output} 上方`);
  assert.ok(await app.action('copy-output').isVisible());
}

test('.5 创建冲突改选 .1，加入复制、核对返回和稍后重开，接收一次后再开', async context => {
  const app = await inviteOne(context);
  await inputAboveOutput(app, 'receipt-input', 'one-time-join-credential');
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
  await guest.click('open-edit');
  await guest.page.getByText('我的加入回执', { exact: true }).click();
  await guest.click('copy-join-receipt');
  const copies = await guest.page.evaluate(() => window.copies);
  assert.deepEqual(copies, [receipt, receipt, receipt]);
  assert.deepEqual(app.requests('review_member_receipt'), []);
  await app.field('receipt-input').fill(credential);
  assert.ok(await app.action('review-receipt').isDisabled());
  await app.page.evaluate(text => { window.clipboardInput = text; }, copies[0]);
  await app.click('paste-text');
  assert.equal(await app.field('receipt-input').inputValue(), receipt);
  await app.click('invitation-manager');
  await app.action('select-reservation').getByText(/待核对/).waitFor();
  await app.click('select-reservation');
  assert.equal(await app.field('receipt-input').inputValue(), receipt);
  await app.click('finish-add-member');
  await reopen(app);
  assert.equal(await app.field('receipt-input').inputValue(), receipt);
  await reviewOnce(app);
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
  await reviewOnce(app);
  await app.click('create-connection-invite');
  await sendPrompt(app, assigned, '4');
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
  await guest.click('paste-connection');
  const invite = await app.page.evaluate(() => window.copies.at(-1));
  await guest.page.evaluate(text => { window.clipboardInput = text; }, invite);
  assert.equal(await guest.page.evaluate(() => window.clipboardReads), 0);
  await guest.click('paste-text');
  assert.equal(await guest.field('exchange').inputValue(), invite);
  assert.deepEqual(guest.requests('join_member_invite'), []);
  await guest.page.getByRole('button', { name: '接受对方邀请', exact: true }).click();
  await inputAboveOutput(guest, 'exchange', 'one-time-reply');
  assert.deepEqual(guest.requests('join_member_invite'), [{ invite }]);
  assert.deepEqual(await guest.page.evaluate(() => window.copies), []);
  await guest.click('copy-output');
  await app.field('exchange').fill(await guest.page.evaluate(() => window.copies[0]));
  assert.deepEqual(app.requests('submit_member_reply'), []);
  app.handlers.submit_member_reply = () => ({ view: running([], reservations, '5'), error: null });
  await app.click('submit-reply');
  await app.page.getByText('应答已提交，正在等待连接。').waitFor();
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

async function sendPrompt(app, peer, seq, local = creator) {
  await app.deliver('engine-event', { instance_id: 'a'.repeat(32), seq,
    event: { PairingPrompt: { peer, kind: 'invite', text: envelope(local, 'INV') } } });
  await inputAboveOutput(app, 'exchange', 'one-time-invite');
  await app.click('copy-output');
}

test('交叉邀请双方接受且均为 connecting 时，输入和输出可用，仅较小 IP 提交对方应答', async context => {
  const low = '10.77.0.2';
  const high = '10.77.0.10';
  async function initiate(local, peer) {
    const app = await desktop(context, configured(local, 'joiner', [{ ip: peer, label: '另一台设备' }]));
    const connecting = running([member(peer, 'connecting')], [], '3');
    app.handlers.create_member_invite = () => ({ view: running([member(peer, 'pairing')], [], '2'), error: null });
    app.handlers.join_member_invite = () => ({ view: connecting, error: null });
    await app.click('start-network');
    await app.page.locator(`[data-peer-row="${peer}"]`).getByText('连接', { exact: true }).click();
    await sendPrompt(app, peer, '2', local);
    const invite = await app.page.evaluate(() => window.copies[0]);
    assert.equal(invite, envelope(local, 'INV'));
    return { ...app, local, peer, invite, connecting };
  }
  const [smaller, larger] = await Promise.all([initiate(low, high), initiate(high, low)]);
  const clients = [smaller, larger];
  await smaller.field('exchange').fill(larger.invite);
  await larger.field('exchange').fill(smaller.invite);
  await Promise.all(clients.map(app => app.click('generate-reply')));
  for (const app of clients) {
    await app.page.getByText('正在等待连接应答文本…').waitFor();
    assert.deepEqual(app.requests('join_member_invite'), [{ invite: envelope(app.peer, 'INV') }]);
    await app.deliver('engine-event', { instance_id: app.connecting.instance_id, seq: '4',
      event: { PairingPrompt: { peer: app.peer, kind: 'reply', text: envelope(app.local, 'REP') } } });
    await app.deliver('engine-changed', { ...app.connecting, event_seq: '5' });
    await inputAboveOutput(app, 'exchange', 'one-time-reply');
    assert.ok(await app.field('exchange').isEditable(), `${app.local} 输入被锁定`);
    assert.ok(await app.action('paste-text').isEnabled());
    await app.click('copy-output');
    assert.deepEqual(await app.page.evaluate(() => window.copies), [app.invite, app.invite, envelope(app.local, 'REP')]);
    assert.deepEqual(app.requests('submit_member_reply'), []);
  }
  await smaller.page.getByText(/双方都接受.*由本机提交/).waitFor();
  await larger.page.getByText(/双方都接受.*由 10\.77\.0\.2 提交/).waitFor();
  const reply = await larger.page.evaluate(() => window.copies.at(-1));
  await smaller.page.evaluate(text => { window.clipboardInput = text; }, reply);
  await smaller.click('paste-text');
  assert.equal(await smaller.field('exchange').inputValue(), reply);
  assert.equal(await smaller.page.getByTestId('one-time-reply').innerText(), envelope(low, 'REP'));
  assert.deepEqual(smaller.requests('submit_member_reply'), []);
  smaller.handlers.submit_member_reply = () => ({ view: { ...smaller.connecting, event_seq: '6' }, error: null });
  await smaller.click('submit-reply');
  await smaller.page.getByText('应答已提交，正在等待连接。').waitFor();
  assert.deepEqual(smaller.requests('submit_member_reply'), [{ peer: high, reply }]);
  assert.deepEqual(larger.requests('submit_member_reply'), []);
  for (const app of clients) {
    assert.deepEqual(app.requests('cancel_member_pairing'), []);
    assert.deepEqual(app.requests('reserve_member'), []);
    const view = running([member(app.peer, 'connected')], [], '7');
    app.handlers.refresh_engine_status = () => view;
    await app.deliver('engine-event', { instance_id: view.instance_id, seq: '7',
      event: { PeerState: { peer: app.peer, state: 'connected' } } });
    await app.page.locator(`[data-peer-row="${app.peer}"]`).getByText('断开', { exact: true }).waitFor();
  }
});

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
  await app.click('paste-text');
  await app.page.getByText(/未读取到剪贴板文本/).waitFor();
  assert.equal(await app.page.getByTestId('one-time-invite').innerText(), envelope(creator, 'INV'));
  assert.deepEqual(app.requests('submit_member_reply'), []);
  await app.field('exchange').fill(envelope(other, 'REP'));
  assert.ok(await app.action('submit-reply').isDisabled());
  const reply = envelope(assigned, 'REP');
  await app.field('exchange').fill(reply);
  app.handlers.submit_member_reply = () => ({ view: pairing, error: null });
  await app.click('submit-reply');
  await app.page.getByText('应答已提交，正在等待连接。').waitFor();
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

test('引擎事件重绘不打断正在输入的字段焦点与选区', async context => {
  const app = await desktop(context);
  await app.click('role-create');
  const field = app.field('network-name');
  await field.fill('我的网络');
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')), 'network-name');
  await app.deliver('engine-changed', { ...stopped, event_seq: '9' });
  const focused = await app.page.evaluate(() => ({
    field: document.activeElement?.getAttribute('data-field'),
    start: document.activeElement?.selectionStart,
    end: document.activeElement?.selectionEnd,
  }));
  assert.equal(focused.field, 'network-name');
  assert.equal(focused.start, 4);
  assert.equal(focused.end, 4);
  assert.equal(await field.inputValue(), '我的网络');
});

test('页面恢复可见后重新聚焦最后聚焦的字段', async context => {
  const app = await desktop(context);
  await app.click('role-create');
  await app.field('network-name').fill('工作室');
  await app.page.evaluate(() => document.activeElement?.blur());
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field') ?? null), null);
  await app.page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')), 'network-name');
  assert.equal(await app.field('network-name').inputValue(), '工作室');
});


test('窗口重新聚焦时只恢复真正丢失的焦点，不抢走用户刚点的按钮', async context => {
  const app = await desktop(context);
  await app.click('role-create');
  await app.field('network-name').fill('工作室');
  // The user deliberately focused a button (not a text field) before the
  // window was deactivated: the restore event must not steal it back.
  await app.page.evaluate(() => document.querySelector('[data-action="cancel-wizard"]').focus());
  await app.page.evaluate(() => window.dispatchEvent(new Event('focus')));
  assert.equal(
    await app.page.evaluate(() => document.activeElement?.getAttribute('data-action')),
    'cancel-wizard',
  );
  // A genuinely lost focus (body) is restored to the last text field.
  await app.page.evaluate(() => document.activeElement?.blur());
  await app.page.evaluate(() => window.dispatchEvent(new Event('focus')));
  assert.equal(
    await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')),
    'network-name',
  );
  assert.equal(await app.field('network-name').inputValue(), '工作室');
});

test('切回窗口时并发重绘或抢焦点，按钮仍一次点击命中且不回归 39 的输入框聚焦', async context => {
  const app = await desktop(context, configured(creator));
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  // Let the 120ms coalesced status refresh settle so this test drives re-renders itself.
  await app.page.waitForTimeout(300);

  // Re-render while the pointer is held down on a button: the node must stay
  // alive until click so the action fires once with layout at a non-zero offset (ticket 44).
  await app.page.evaluate(() => window.scrollTo(0, 80));
  const rect = await app.page.evaluate(() => {
    const button = document.querySelector('[data-action="open-edit"]');
    const box = button.getBoundingClientRect();
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  });
  assert.ok(rect.x > 0 && rect.y > 0, 'held button has a visible box');
  await app.page.mouse.move(rect.x, rect.y);
  await app.page.mouse.down();
  await app.deliver('engine-changed', stopped);
  await app.deliver('engine-event', { instance_id: 'a'.repeat(32), seq: '3',
    event: { PeerState: { peer: assigned, state: 'idle' } } });
  await app.page.mouse.up();
  await app.field('network-name').waitFor();
  // The deferred re-render flushes after the click without losing the edit screen,
  // and the event's 120ms coalesced status refresh settles before typing below.
  await app.page.waitForTimeout(300);
  assert.equal(await app.field('network-name').count(), 1);
  assert.equal(await app.requests('reserve_member').length, 0);

  // Ticket 39 regression: an engine event re-render during typing keeps focus/selection.
  const note = app.field('network-name');
  await note.fill('工作室');
  await note.evaluate(el => el.setSelectionRange(1, 2));
  await app.deliver('engine-changed', { ...stopped, event_seq: '9' });
  const preserved = await app.page.evaluate(() => ({
    field: document.activeElement?.getAttribute('data-field'),
    start: document.activeElement?.selectionStart,
    end: document.activeElement?.selectionEnd,
  }));
  assert.deepEqual(preserved, { field: 'network-name', start: 1, end: 2 });

  // Ticket 44 focus guard: switching back while pressing a button (focus lost
  // to body) must not pull focus back to the previous field before the click lands.
  const cancel = await app.page.evaluate(() => {
    document.activeElement?.blur();
    // Fires after main.ts's root pointerdown listener, before the browser's
    // default mousedown→focus of the pressed button.
    window.addEventListener('pointerdown', () => window.dispatchEvent(new Event('focus')), { once: true });
    const button = document.querySelector('[data-action="cancel-edit"]');
    const box = button.getBoundingClientRect();
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  });
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field') ?? null), null);
  await app.page.mouse.move(cancel.x, cancel.y);
  await app.page.mouse.down();
  const during = await app.page.evaluate(() => ({
    field: document.activeElement?.getAttribute('data-field') ?? null,
    action: document.activeElement?.getAttribute("data-action") ?? null,
  }));
  assert.equal(during.field, null);
  await app.page.mouse.up();
  await app.action('start-network').waitFor();
});

// Ticket 44 part 2: every data-field input keeps focus, value and selection
// while engine events and coalesced status refreshes arrive during typing.
async function refreshFirehose(app) {
  await app.page.evaluate(() => {
    window.__firehose = setInterval(() => {
      const seq = String(Date.now());
      window.deliver('engine-event', { instance_id: 'a'.repeat(32), seq,
        event: { PeerState: { peer: '10.77.0.1', state: 'idle' } } });
      window.deliver('engine-changed', { ...window.__status, instance_id: 'a'.repeat(32), event_seq: seq });
    }, 60);
  });
}

async function stopFirehose(app) {
  await app.page.evaluate(() => clearInterval(window.__firehose));
}

async function typeWhileRefreshing(app, field, text) {
  const input = app.field(field);
  await input.waitFor();
  await input.click();
  await app.page.keyboard.press('Control+A');
  await app.page.keyboard.type(text, { delay: 25 });
  await app.page.waitForTimeout(220);
  return app.page.evaluate(name => ({
    field: document.activeElement?.getAttribute('data-field') ?? null,
    value: document.querySelector(`[data-field="${name}"]`)?.value ?? null,
    start: document.activeElement?.selectionStart ?? null,
    end: document.activeElement?.selectionEnd ?? null,
  }), field);
}

test('票 44：新建邀请 → 新建预留 → 指定 IP 在并发刷新下保持焦点与已输入内容', async context => {
  const app = await desktop(context, configured(creator));
  // Reservations alternate []/[one row] so every refresh changes the markup.
  let count = 0;
  const row = { assigned, inviter: creator, state: 'offered', session: 'idle', epoch: '1',
    owner: true, persisted: true, pending_broadcast: true };
  app.handlers.refresh_engine_status = () => {
    count++;
    const view = count % 2 ? running([], [row], String(count + 1)) : running([], [], String(count + 1));
    app.page.evaluate(status => { window.__status = status; }, view.status).catch(() => {});
    return view;
  };
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  await app.click('invite-device');
  const field = app.field('requested-ip');
  await field.waitFor();
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')), 'requested-ip');
  await refreshFirehose(app);
  const typed = await typeWhileRefreshing(app, 'requested-ip', '10.77.0.9');
  assert.deepEqual(typed, { field: 'requested-ip', value: '10.77.0.9', start: 9, end: 9 });
  // Mid-string edit keeps its caret too.
  await app.page.evaluate(() => document.querySelector('[data-field="requested-ip"]').setSelectionRange(3, 4));
  await app.page.keyboard.type('7');
  await app.page.waitForTimeout(200);
  assert.equal(await field.inputValue(), '10.77.0.9'.slice(0, 3) + '7' + '10.77.0.9'.slice(4));
  assert.equal(await app.page.evaluate(() => document.activeElement?.selectionStart), 4);
  await stopFirehose(app);
});

test('票 44：全部 data-field 输入框在并发重绘下保持焦点、值与选区', async context => {
  const app = await desktop(context);
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('role-create');
  await refreshFirehose(app);
  for (const [field, text] of [['network-name', 'my-net'], ['local-display-name', 'room'], ['creator-ip', '10.77.0.5']]) {
    const typed = await typeWhileRefreshing(app, field, text);
    assert.deepEqual(typed, { field, value: text, start: text.length, end: text.length }, field);
  }
  await stopFirehose(app);
});

test('票 44：新建预留立即聚焦地址框，跨界面切换后不把旧界面字段恢复到新界面', async context => {
  const app = await desktop(context, configured(creator));
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('invite-device');
  await app.field('requested-ip').waitFor();
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')), 'requested-ip');
  // Remember a field on the reservation screen, then leave for the console and
  // lose focus there: the old screen's field must not be focused again.
  await app.page.evaluate(() => document.activeElement?.blur());
  await app.page.evaluate(() => window.dispatchEvent(new Event('focus')));
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field')), 'requested-ip');
  await app.click('finish-add-member');
  await app.action('start-network').waitFor();
  await app.page.evaluate(() => document.activeElement?.blur());
  await app.page.evaluate(() => window.dispatchEvent(new Event('focus')));
  assert.equal(await app.page.evaluate(() => document.activeElement?.getAttribute('data-field') ?? null), null);
  assert.equal(await app.field('requested-ip').count(), 0);
});

test('票 44：设置右侧全部输入框（身份、备注、成员备注）在并发重绘下保持焦点、值与选区', async context => {
  const app = await desktop(context, configured(creator, 'creator', [{ ip: other, label: '电脑' }]));
  app.saved.networks = [{ id: 'a'.repeat(32), name: '周末', creator_id: 'b'.repeat(32), creator_device: '游戏电脑' }];
  app.saved.personal_note = '原备注';
  app.handlers.refresh_engine_status = () => stopped;
  await app.page.reload();
  await app.action('start-network').waitFor();
  // The stopped engine view never turns the settings screen read-only.
  await app.page.evaluate(() => { window.__status = { ...window.__stoppedStatus }; });
  await app.click('open-edit');
  await refreshFirehose(app);
  for (const [field, text] of [
    ['network-name', 'room-net'], ['local-display-name', 'box'], ['personal-note', 'note'],
    ['member-note', 'spare'], ['identity-network-name', 'weekend'], ['identity-device-name', 'pc'],
  ]) {
    const typed = await typeWhileRefreshing(app, field, text);
    assert.deepEqual(typed, { field, value: text, start: text.length, end: text.length }, field);
  }
  // Identity validation follows the draft in place while typing stays intact.
  await app.field('identity-network-name').fill('');
  assert.ok(await app.action('save-network-identity').isDisabled());
  assert.equal(await app.field('identity-network-name').evaluate(el => document.activeElement === el), true);
  await stopFirehose(app);
});

test('票 44：入网凭证输入框在并发重绘下保持焦点与选区', async context => {
  const app = await desktop(context);
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('role-join');
  await refreshFirehose(app);
  const credential = await typeWhileRefreshing(app, 'credential', 'p2pjoin1:AAAA');
  assert.deepEqual(credential, { field: 'credential', value: 'p2pjoin1:AAAA', start: 13, end: 13 });
  await stopFirehose(app);
});

test('票 44：回执输入在并发重绘下保持焦点与选区', async context => {
  const app = await desktop(context, configured(creator));
  const row = { assigned, inviter: creator, state: 'offered', session: 'idle', epoch: '1',
    owner: true, persisted: true, pending_broadcast: true };
  app.saved.offline_reservations = [row];
  app.handlers.start_network = () => running([], [row], '2');
  app.handlers.refresh_engine_status = () => running([], [row], '2');
  await app.click('start-network');
  await app.action('stop-network').waitFor();
  await app.click('manage-invites');
  const selectRes = app.page.locator('[data-action="select-reservation"]');
  await selectRes.waitFor();
  await selectRes.click();
  await app.page.getByRole('button', { name: '粘贴对方回执', exact: true }).click();
  await app.field('receipt-input').waitFor();
  await app.page.evaluate(status => { window.__status = status; }, running([], [row], '2').status);
  await refreshFirehose(app);
  const receiptState = await typeWhileRefreshing(app, 'receipt-input', receipt);
  assert.deepEqual(receiptState, { field: 'receipt-input', value: receipt, start: receipt.length, end: receipt.length });
  await stopFirehose(app);
});

test('票 44：数据目录输入框在并发重绘下保持焦点与选区', async context => {
  const app = await desktop(context);
  app.saved.phase = 'needs_data_dir';
  app.handlers.refresh_engine_status = () => stopped;
  await app.page.reload();
  await app.field('data-dir').waitFor();
  await refreshFirehose(app);
  const typed = await typeWhileRefreshing(app, 'data-dir', 'D:/net-data');
  assert.deepEqual(typed, { field: 'data-dir', value: 'D:/net-data', start: 11, end: 11 });
  await stopFirehose(app);
});

test('票 44：连接文本输入框（邀请管理/粘贴连接/应答）在并发重绘下保持焦点与选区', async context => {
  const app = await desktop(context, configured(creator));
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('start-network');
  // paste-invite step (connection box)
  await app.click('paste-connection');
  await app.field('exchange').waitFor();
  await refreshFirehose(app);
  const invite = await typeWhileRefreshing(app, 'exchange', 'p2pnet1:abc');
  assert.deepEqual(invite, { field: 'exchange', value: 'p2pnet1:abc', start: 11, end: 11 });
  await stopFirehose(app);
  // invitation manager without a selection also renders the connection box
  await app.click('finish-add-member');
  await app.click('manage-invites');
  await app.field('exchange').waitFor();
  await refreshFirehose(app);
  const manager = await typeWhileRefreshing(app, 'exchange', 'hello');
  assert.deepEqual(manager, { field: 'exchange', value: 'hello', start: 5, end: 5 });
  await stopFirehose(app);
});

test('票 44：手动配对地址在并发重绘下保持焦点与选区', async context => {
  const app = await desktop(context, configured(creator));
  app.handlers.refresh_engine_status = () => stopped;
  await app.click('start-network');
  // The manual-pairing screen has no rendered trigger in this build (the
  // method screen that hosts it is unreachable); dispatch its real action
  // through the root click handler to exercise manual-peer's focus stability.
  await app.page.evaluate(() => {
    const trigger = document.createElement('button');
    trigger.dataset.action = 'open-manual-pairing';
    trigger.hidden = true;
    document.querySelector('#app').appendChild(trigger);
    trigger.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  await app.field('manual-peer').waitFor();
  await refreshFirehose(app);
  const typed = await typeWhileRefreshing(app, 'manual-peer', '10.77.0.3');
  assert.deepEqual(typed, { field: 'manual-peer', value: '10.77.0.3', start: 9, end: 9 });
  await stopFirehose(app);
});
