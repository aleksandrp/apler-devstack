'use strict';
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (s, r = document) => r.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

const tx = (key, params) => esc(t(key, params));

const actionGlyphs = {
  open: 'E8A7', check: 'E73E', folder: 'E8B7', delete: 'E74D',
  add: 'E710', play: 'E768', restart: 'E72C', stop: 'E71A',
  log: 'E8A5', download: 'E896', edit: 'E70F', copy: 'E8C8',
  reset: 'E777', extensions: 'EA86', key: 'E8D7', list: 'E8FD',
  save: 'E74E', close: 'E711', report: 'E9F9', lock: 'E72E',
  show: 'E890', hide: 'E8F4', database: 'E958',
  terminal: 'E756', info: 'E946', more: 'E712',
  code: 'E943', globe: 'E774', process: 'E9F5', pin: 'E718', unpin: 'E77A',
};

function actionIcon(name) {
  return `<span class="ui-icon" aria-hidden="true">&#x${actionGlyphs[name]};</span>`;
}

const state = { tab: 'sites', profiles: null, db: null, dbLists: {}, ports: null, ov: null, busy: false, serviceBusy: false, phpRemote: null, templates: null, https: null, debugText: '', debugDir: '', siteProgress: null, lastReadySite: null, taskTitle: '', environment: 'services', runtimes: null, desktop: null, portDraft: new Map() };

// ---------- helpers ----------
let toastTimer;
function toast(msg, isErr = false) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = isErr ? 'err' : '';
  // Reopen the popover so that it sits above any dialog opened in the meantime.
  if (t.matches(':popover-open')) t.hidePopover();
  t.showPopover();
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.hidePopover(), isErr ? 9000 : 3500);
}

async function showServiceOutcome(cmd, args) {
  const outcomes = await invoke(cmd, args).catch(() => null);
  if (!outcomes) {
    toast(t('service_command_failed'), true);
    return;
  }
  const list = Array.isArray(outcomes) ? outcomes : [outcomes];
  const messages = list.map(({ name, status }) => `${name}: ${t('service_' + status)}`);
  toast(messages.join('\n') || t('no_services'), list.some(({ status }) => status === 'failed'));
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(t(String(e)), true);
    throw e;
  }
}

function formatUnit(value, unit) {
  return new Intl.NumberFormat(preferences.language, { style: 'unit', unit, unitDisplay: 'short', maximumFractionDigits: 1 }).format(value);
}

function formatDbSize(bytes) {
  const units = ['byte', 'kilobyte', 'megabyte', 'gigabyte', 'terabyte'];
  let unitIndex = 0;
  let size = bytes;
  while (size>= 1024 && unitIndex < units.length - 1) {
    size /= 1024;
    unitIndex += 1;
  }
  return formatUnit(size, units[unitIndex]);
}

function fmtUptime(s) {
  if (!s) return '—';
  if (s < 60) return formatUnit(s, 'second');
  if (s < 3600) return formatUnit(Math.floor(s / 60), 'minute');
  return formatUnit(Math.floor(s / 3600), 'hour') + ' ' + formatUnit(Math.floor((s % 3600) / 60), 'minute');
}

function setBusyUi(on, title = '') {
  state.busy = on;
  state.taskTitle = title;
  $('#busy-dot').hidden = !on;
  $('#task-title').textContent = on ? t('in_progress') + ': ' + title : '';
  renderTaskBar();
  document.querySelectorAll('[data-task]').forEach((b) => (b.disabled = on || state.serviceBusy));
  document.querySelectorAll('[data-act="svc"], [data-act="site-start"]').forEach(button => {
    if (on || state.serviceBusy) button.setAttribute('aria-disabled', 'true');
    else button.removeAttribute('aria-disabled');
  });
  renderAppUpdate();
}

// Running or failed task, shown on every tab except the log and the site progress card.
function renderTaskBar() {
  const failed = !state.busy && state.taskFailed;
  const shown = state.tab !== 'log' && (failed || state.busy && !((state.siteProgress || state.quick?.running) && state.tab === 'sites'));
  const text = failed ? `${state.taskFailed}: ${t('task_failed')}` : `${t('in_progress')}: ${state.taskTitle}`;
  $('#task-bar').hidden = !shown;
  $('#task-bar').classList.toggle('failed', Boolean(failed));
  $('#task-bar-close').hidden = !failed;
  if (shown && $('#task-bar-text').textContent !== text) $('#task-bar-text').textContent = text;
}

let rackMarkup;

// ---------- cockpit ----------
function renderRack() {
  const rack = $('#rack');
  const services = state.ov.services;
  const running = services.filter(s => s.running);
  const memory = running.reduce((sum, s) => sum + s.mem_mb, 0);
  const ca = state.ov.https_ca;
  const markup = `<div class="rack-head">
      <div><h3>${tx('services')}</h3>
        <p class="rack-summary">${tx('service_count', { active: running.length, total: services.length })} · ${esc(formatUnit(memory, 'megabyte'))}</p></div>
      ${ca ? '<span class="badge ok">HTTPS</span>' : ''}
    </div>
    <div class="rack-list">${services.map(s => {
      const ports = [s.port, s.extra_port].filter(Boolean).map(p => ':' + p).join(', ');
      const { label, type } = serviceStateInfo(s);
      const detail = [t(label), ports, s.running && formatUnit(s.mem_mb, 'megabyte')].filter(Boolean).join(' · ');
      return `<div class="rack-row ${type}">
        <span class="rack-dot" aria-hidden="true"></span>
        <div class="rack-text"><strong>${esc(s.label || s.name)}</strong><small>${esc(s.version && s.version !== 'site' ? s.version : '')}</small>
          <span class="rack-detail">${esc(detail)}</span></div>
        <button type="button" class="rack-restart" title="${tx('restart')}" aria-label="${tx('restart')} · ${esc(s.label || s.name)}"
          data-act="svc" data-name="${esc(s.name)}" data-do="restart" ${s.running && s.exe_ok ? '' : 'disabled'}>${actionIcon('restart')}</button>
        <button type="button" class="switch" role="switch" aria-checked="${s.running}" aria-label="${esc(s.label || s.name)}"
          data-act="svc" data-name="${esc(s.name)}" data-do="${s.running ? 'stop' : 'start'}" ${s.running || s.exe_ok && !s.port_open ? '' : 'disabled'}><span class="thumb"></span></button>
      </div>`;
    }).join('') || `<p class="muted small">${tx('no_services')}</p>`}</div>`;
  if (markup === rackMarkup) return;
  const focused = document.activeElement?.closest('#rack button');
  const scroll = $('.rack-list')?.scrollTop ?? 0;
  rackMarkup = markup;
  rack.innerHTML = markup;
  $('.rack-list').scrollTop = scroll;
  if (focused) {
    const buttons = rack.querySelectorAll(`[data-name="${CSS.escape(focused.dataset.name)}"]`);
    const replacement = [...buttons].find(button => button.className === focused.className && !button.disabled);
    (replacement ?? [...buttons].find(button => !button.disabled))?.focus({ preventScroll: true });
  }
  setBusyUi(state.busy, state.taskTitle);
}

// ---------- bulk actions: which services take part ----------
async function runBulk(action) {
  const targets = bulkTargets(state.ov?.services ?? [], action);
  if (!targets.length) { toast(t('bulk_none'), true); return; }
  toast(t('working_services'));
  const list = await runBulkServices(targets, action, invoke);
  toast(list.map(({ name, status }) => `${name}: ${t('service_' + status)}`).join('\n') || t('no_services'),
    list.some(({ status }) => status === 'failed'));
}

// ---------- diagnostics visibility ----------
function diagnosticsEnabled() { return readPreference('diagnostics') === 'on'; }
function applyDiagnostics() {
  const on = diagnosticsEnabled();
  $('#nav-debug').hidden = !on;
  if (!on && state.tab === 'debug') showTab('settings');
}

// ---------- tabs ----------
function showTab(name) {
  if (state.tab !== name) $('main').scrollTop = 0;
  state.tab = name;
  document.querySelectorAll('#nav button').forEach((button) => {
    const active = button.dataset.tab === name;
    button.classList.toggle('active', active);
    if (active) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  });
  document.querySelectorAll('.tab').forEach((s) => (s.hidden = s.id !== 'tab-' + name));
  renderTaskBar();
  if (name === 'services' && state.ov) renderServices();
  if (name === 'sites' && state.ov) { renderRack(); renderSites(); renderLogTail(); }
  if (name === 'services' || name === 'sites') refresh();
  if (name === 'sites') loadProfiles();
  if (name === 'environment') selectEnvironment(state.environment);
  if (name === 'settings' && !$('#ui-language')) { renderSettings(); loadDesktop(); }
  if (name === 'db') { renderDb(); loadDb(); }
  if (name === 'log') { const l = $('#log'); l.scrollTop = l.scrollHeight; }
}

let overviewRequest = 0;
let overviewPending = 0;
async function refresh(live = false) {
  if (live && overviewPending) return;
  const request = ++overviewRequest;
  overviewPending += 1;
  try {
    const overview = await invoke('overview');
    if (request !== overviewRequest) return;
    state.ov = overview;
  } catch (e) {
    if (!live && request === overviewRequest) toast(String(e), true);
    return;
  } finally {
    overviewPending -= 1;
  }
  renderFoot();
  if (state.tab === 'services') renderServices(live);
  if (state.tab === 'sites') {
    renderRack();
    if (!live || !siteSelectOpen() && !$('.site-menu:popover-open')) renderSites(live);
  }
  if (state.tab === 'environment') renderEnvironment();
}

function renderFoot() {
  $('#foot').textContent = t('data_directory');
  $('#foot').title = state.ov.root;
}

// ---------- services ----------
let servicesLayout;

function uninstallButton(kind, name, label) {
  const title = t('delete') + ' · ' + label;
  return `<button class="with-icon sm ghost danger" data-act="uninstall" data-task data-kind="${esc(kind)}" data-name="${esc(name)}" data-label="${esc(label)}" aria-label="${esc(title)}" title="${esc(title)}" ${state.busy ? 'disabled' : ''}>${actionIcon('delete')}<span>${tx('delete')}</span></button>`;
}

function serviceStateInfo(service) {
  if (!service) return { type: 'bad', label: 'not_installed' };
  let type = '', label = 'stopped';
  if (!service.exe_ok) { type = 'bad'; label = 'damaged'; }
  else if (service.running) {
    const responding = !service.port || service.port_open;
    type = responding ? 'ok' : 'warn';
    label = responding ? 'running' : 'not_responding';
  } else if (service.port_open) { type = 'bad'; label = 'port_busy'; }
  return { type, label };
}

function serviceState(service) {
  const { type, label } = serviceStateInfo(service);
  return `<span class="service-state ${type}"><span class="dot" aria-hidden="true"></span>${tx(label)}</span>`;
}

function renderServices(live = false) {
  const ov = state.ov;
  const el = $('#tab-services');
  const active = ov.services.filter((service) => service.running).length;
  const memory = ov.services.reduce((total, service) => total + service.mem_mb, 0);
  const layout = JSON.stringify([
    preferences.language, ov.apache_installed, ov.mariadb_installed,
    ov.services.map(({ mem_mb, uptime, ...service }) => service),
  ]);
  const memoryLabel = formatUnit(memory, 'megabyte');
  const metrics = ov.services.map(s => ({
    memory: s.running ? formatUnit(s.mem_mb, 'megabyte') : '—',
    uptime: s.running ? fmtUptime(s.uptime) : '—',
  }));
  if (live && contextMenu.matches(':popover-open')) return;
  if (live && layout === servicesLayout) {
    const total = $('.service-total-memory', el);
    if (total) total.textContent = memoryLabel;
    el.querySelectorAll('.service-row').forEach((row, index) => {
      for (const [metric, value] of Object.entries(metrics[index])) {
        const cell = row.querySelector('[data-service-metric="' + metric + '"]');
        if (cell.textContent !== value) cell.textContent = value;
      }
    });
    return;
  }

  closeContextMenu();
  servicesLayout = layout;
  const downloadable = { mailpit: 'Mailpit', redis: 'Redis', memcached: 'Memcached' };
  const rows = ov.services.map((s, index) => {
    const status = serviceState(s);
    const installName = { apache: 'Apache', mariadb: 'MariaDB', ...downloadable }[s.name];
    const installArgs = s.name === 'apache' ? ['apache', 'install'] : ['pkg', 'install', s.name];
    const action = (icon, key, attrs) => {
      const label = tx(key);
      return `<button class="with-icon sm ghost" title="${label}" ${attrs}>${actionIcon(icon)}<span class="service-action-label">${label}</span></button>`;
    };
    const serviceAction = (glyph, key) =>
      action(glyph, key, `data-act="svc" data-name="${esc(s.name)}" data-do="${key}"`);
    const fix = !s.exe_ok && installName
      ? action('download', 'reinstall', `data-act="task" data-task data-title="${tx('reinstall_named', { name: installName })}" data-args='${esc(JSON.stringify(installArgs))}'`)
      : '';
    const controls = s.running
      ? serviceAction('restart', 'restart') + serviceAction('stop', 'stop')
      : s.exe_ok ? serviceAction('play', 'start') : '';
    return `<tr class="service-row">
      <th scope="row"><span class="service-name">${esc(s.label || s.name)}</span>${s.version && s.version !== 'site' ? `<small>${esc(s.version)}</small>` : ''}${s.pid ? `<small>PID ${s.pid}</small>` : ''}</th>
      <td>${status}</td>
      <td class="service-value">${s.port ?? '-'}${s.extra_port ? `<small>${s.name === 'mailpit' ? 'SMTP' : 'HTTPS'} ${s.extra_port}</small>` : ''}</td>
      <td class="service-value" data-service-metric="memory">${esc(metrics[index].memory)}</td>
      <td class="service-value" data-service-metric="uptime">${esc(metrics[index].uptime)}</td>
      <td class="bulk-cell">${s.name.startsWith('job-') ? '' : `<input type="checkbox" class="bulk-check" ${inBulk(s) ? 'checked' : ''}
        data-act="bulk-toggle" data-name="${esc(s.name)}" title="${tx('bulk_include')}" aria-label="${tx('bulk_include')} · ${esc(s.label || s.name)}">`}</td>
      <td><div class="service-actions">
        ${fix}
        ${s.name === 'mailpit' && s.running ? action('open', 'open_mailpit', `data-act="open-url" data-url="http://127.0.0.1:${s.port}"`) : ''}
        ${controls}
        ${action('log', 'log', `data-act="svc-log" data-name="${esc(s.name)}"`)}
        ${s.name.startsWith('job-') ? '' : uninstallButton(s.site_service ? 'site-service' : 'package', s.name, s.label || s.name)}
      </div></td>
    </tr>`;
  }).join('');

  const missing = [];
  if (!ov.apache_installed) missing.push(`<div class="card"><h4>${tx('missing_named', { name: 'Apache' })}</h4>
    <p class="muted">${tx('apache_help')}</p>
    <button class="with-icon primary" data-act="task" data-task data-title="${tx('install_named', { name: 'Apache' })}" data-args='["apache","install"]'>${actionIcon('download')}${tx('install_named', { name: 'Apache' })}</button></div>`);
  if (!ov.mariadb_installed) missing.push(`<div class="card"><h4>${tx('missing_named', { name: 'MariaDB' })}</h4>
    <p class="muted">${tx('mariadb_help')}</p>
    <button class="with-icon primary" data-act="task" data-task data-title="${tx('install_named', { name: 'MariaDB' })}" data-args='["pkg","install","mariadb"]'>${actionIcon('download')}${tx('install_named', { name: 'MariaDB' })}</button></div>`);

  for (const [service, name] of Object.entries(downloadable)) {
    if (ov.services.some((installed) => installed.name === service)) continue;
    missing.push(`<div class="card">
      <h4>${name}</h4>
      <div class="row"><button class="with-icon primary" data-act="task" data-task data-title="${tx('install_named', { name })}" data-args='${JSON.stringify(['pkg', 'install', service])}'>${actionIcon('download')}${tx('install_named', { name })}</button></div>
    </div>`);
  }
  el.innerHTML = `<div class="head service-heading">
    <div><h2>${tx('services')}</h2>
      ${rows ? `<p class="service-summary">
        <span>${tx('services_running')} ${tx('service_count', { active, total: ov.services.length })}</span>
        <span><span class="sr-only">${tx('service_memory')} </span><span class="service-total-memory">${esc(memoryLabel)}</span></span>
      </p>` : ''}
      </div>
    </div>
    ${rows ? `<table class="services-table" aria-label="${tx('services')}">
      <thead><tr>${['service', 'status', 'port', 'memory', 'uptime', 'bulk_column', 'actions'].map(key => `<th scope="col">${tx(key)}</th>`).join('')}</tr></thead>
      <tbody>${rows}</tbody>
    </table>` : `<p class="empty">${tx('no_services')}</p>`}
    ${missing.length ? `<div class="setup-cards">${missing.join('')}</div>` : ''}`;
  setBusyUi(state.busy, state.taskTitle);
}

// ---------- quick start ----------
const quickStates = { waiting: 'quick_waiting', started: 'quick_installing', done: 'quick_ready', permission: 'quick_need_permission', failed: 'quick_failed' };
const quickDatabases = ['mariadb', 'mysql', 'postgres', 'postgres18', 'postgres19'];
// Optional parts that are not selected at first.
const quickOptional = new Set(['node']);
let quickMarkup = '';

// Versions and databases to choose from. Until they load, or without internet, the defaults remain.
async function loadQuickOptions() {
  if (state.quickOptions) return;
  state.quickOptions = { php: [], databases: [] };
  const [php, db] = await Promise.allSettled([invoke('php_remote'), invoke('db_servers')]);
  if (php.status === 'fulfilled') state.quickOptions.php = php.value.map(release => release.branch);
  if (db.status === 'fulfilled') state.quickOptions.databases = db.value.installable;
  renderQuickStart();
}

function quickComponents() {
  const ov = state.ov;
  const { php: branch = ov.php_quick_start, database = 'mariadb' } = state.quick?.choice ?? {};
  const find = names => ov.services.find(service => names.includes(service.name) && service.exe_ok);
  const installedDb = find(quickDatabases);
  const branches = state.quickOptions?.php.length ? [...new Set([...state.quickOptions.php, ov.php_quick_start])] : [ov.php_quick_start];
  const databases = state.quickOptions?.databases.length ? state.quickOptions.databases : [{ package: 'mariadb', label: 'MariaDB' }];
  const none = ['', t('quick_none')];
  const list = [
    { id: 'apache', component: 'apache', label: 'Apache', required: true, installed: Boolean(find(['apache'])) },
    { id: 'php', component: branch && 'php', argument: 'php@' + branch, label: 'PHP', value: branch, installed: ov.php_installed.length > 0,
      current: ov.php_default, options: [...branches.map(value => [value, 'PHP ' + value, value === ov.php_quick_start]), none] },
    { id: 'database', component: database, label: t('database'), value: database, installed: Boolean(installedDb),
      current: installedDb && (installedDb.label || installedDb.name), options: [...databases.map(db => [db.package, db.label, db.package === 'mariadb']), none],
      help: ['mariadb', 'mysql'].includes(database) ? 'quick_database' : 'mariadb_help' },
    { id: 'node', component: 'node', label: 'Node.js', installed: ov.managed_node },
    { id: 'mailpit', component: 'mailpit', label: 'Mailpit', installed: Boolean(find(['mailpit'])) },
  ];
  // Composer and WP-CLI run on PHP.
  if (branch || ov.php_installed.length) list.push({ id: 'tools', component: 'tools', label: 'Composer, WP-CLI', installed: ov.composer && ov.wpcli });
  return list;
}

// Sites need Apache. PHP is optional, so its absence matters only until the card is closed.
function quickStartNeeded() {
  const missing = new Set(quickComponents().filter(item => !item.installed).map(item => item.id));
  return !state.ov.sites.length && (missing.has('apache') || missing.has('php') && readPreference('quick-start') !== 'off');
}

function quickStartVisible() {
  return Boolean(state.quick?.steps) || quickStartNeeded() && (state.quick?.opened || readPreference('quick-start') !== 'off');
}

function renderQuickStart() {
  const slot = $('#quick-start-slot');
  const quick = state.quick ?? {};
  const steps = quick.steps;
  const finished = steps && !quick.running;
  const failed = finished && Object.values(steps).some(step => step !== 'done');
  let markup = '';
  if (quickStartVisible()) {
    if (!steps) loadQuickOptions();
    const rows = quickComponents().map(item => {
      const step = steps?.[item.component] ?? (item.installed ? 'done' : undefined);
      const open = !quick.running && step !== 'done' && !(finished && !failed);
      const checkbox = open && !item.options && !item.required;
      const id = 'quick-' + item.id;
      const mark = checkbox
        ? `<input type="checkbox" id="${id}" data-quick="${item.id}" ${(quick.skip ?? quickOptional).has(item.id) ? '' : 'checked'}>`
        : `<span class="quick-mark ${step ?? ''}" aria-hidden="true"></span>`;
      const chosen = item.installed && item.current ? item.current : item.options?.find(([value]) => value === item.value)?.[1];
      const name = item.options && !open && chosen ? (item.id === 'php' && item.installed ? 'PHP ' + chosen : chosen) : item.label;
      const status = step && !(open && step === 'waiting') ? `<span class="quick-state ${step}">${tx(quickStates[step])}</span>`
        : item.required || checkbox ? `<span class="quick-state">${tx(item.required ? 'quick_required' : quickOptional.has(item.id) ? 'quick_optional' : 'quick_recommended')}</span>` : '';
      const select = open && item.options ? `<select id="${id}" class="inline" data-quick-choice="${item.id}">${item.options.map(([value, label, recommended]) =>
        `<option value="${esc(value)}" ${value === item.value ? 'selected' : ''}>${esc(recommended ? `${label} (${t('quick_recommended').toLocaleLowerCase(preferences.language)})` : label)}</option>`).join('')}</select>` : '';
      const tag = checkbox || select ? 'label' : 'div';
      // Next to a dropdown there is no room for a status, so it takes the place of the description.
      const help = select && status || `<small>${tx(item.help ?? 'quick_' + item.id)}</small>`;
      return `<li class="quick-item ${select ? 'quick-choice' : ''}">${mark}<${tag} class="quick-text" ${tag === 'label' ? `for="${id}"` : ''}><strong>${esc(name)}</strong>${help}</${tag}>${select || status}</li>`;
    }).join('');
    const complete = finished && !failed;
    const selected = quickSelection().length;
    markup = `<section class="card quick-start" aria-labelledby="quick-start-title">
      <h3 id="quick-start-title">${tx(complete ? 'quick_done_title' : 'quick_title')}</h3>
      <p class="muted" role="status">${tx(complete ? 'quick_done_help' : failed ? 'quick_failed_help' : quick.running ? 'quick_running_help' : 'quick_intro')}</p>
      <ul class="quick-list">${rows}</ul>
      ${complete ? '' : `<p class="small muted">${tx('quick_permission_note')}</p>`}
      ${quick.running ? '' : `<div class="row">${complete
        ? `<button type="button" class="with-icon primary" data-act="ns-open" data-task>${actionIcon('add')}${tx('new_site')}</button>
           <button type="button" class="ghost" data-act="quick-close">${tx('close')}</button>`
        : `<button type="button" class="with-icon primary" data-act="quick-install" ${selected && !state.busy ? '' : 'disabled'}>${actionIcon(failed ? 'restart' : 'download')}${tx(failed ? 'quick_retry' : 'quick_install_selected')}</button>
           <button type="button" class="ghost" data-act="quick-close">${tx('quick_later')}</button>`}</div>`}
    </section>`;
  }
  if (markup === quickMarkup) return;
  const focused = document.activeElement?.closest('#quick-start-slot :is(input, select)')?.id;
  quickMarkup = markup;
  slot.innerHTML = markup;
  if (focused) $('#' + focused)?.focus({ preventScroll: true });
}

function quickSelection() {
  const { steps, skip = quickOptional } = state.quick ?? {};
  return quickComponents().filter(item => item.component && !skip.has(item.id)
    && (steps?.[item.component] ? steps[item.component] !== 'done' : !item.installed));
}

async function installQuickStart() {
  const items = quickSelection();
  if (!items.length || state.busy) return;
  const names = items.map(item => item.component);
  const previous = state.quick;
  const done = Object.entries(previous?.steps ?? {}).filter(([, step]) => step === 'done');
  state.quick = { ...previous, running: true, steps: Object.fromEntries([...done, ...names.map(name => [name, 'waiting'])]) };
  renderSites();
  try { await call('run_task', { title: t('quick_title'), args: ['quick-start', ...items.map(item => item.argument ?? item.component)] }); }
  catch { state.quick = previous; renderSites(); }
}

function closeQuickStart() {
  try { localStorage.setItem('devstack.quick-start', 'off'); } catch {}
  state.quick = null;
  renderSites();
}

// ---------- sites ----------
async function loadTemplates() {
  if (!state.templates) state.templates = await call('templates_list');
  return state.templates;
}

function siteIconAction(action, icon, label, site, disabled = false) {
  return `<button class="with-icon sm ghost site-icon-action" data-act="${action}" data-name="${esc(site.name)}"
    title="${tx(label)}" aria-label="${tx(label)}" ${disabled ? 'disabled' : ''}>${actionIcon(icon)}</button>`;
}

const siteStacks = { php: 'PHP', js: 'JavaScript / TypeScript', python: 'Python', html: 'HTML' };
const siteListPrefs = (() => {
  try { return JSON.parse(readPreference('site-list')) ?? {}; }
  catch { return {}; }
})();
function saveSiteList() {
  try { localStorage.setItem('devstack.site-list', JSON.stringify(siteListPrefs)); } catch {}
}
function rememberSite(name) {
  if (!name) return;
  siteListPrefs.recent = { ...siteListPrefs.recent, [name]: Date.now() };
  saveSiteList();
}

function siteMenuAction(action, icon, label, site, disabled = false, danger = false) {
  return `<button class="with-icon sm ghost ${danger ? 'danger' : ''}" data-act="${action}" data-name="${esc(site.name)}" ${disabled ? 'disabled' : ''}>${actionIcon(icon)}${tx(label)}</button>`;
}

// Redrawing the list would close an open dropdown. Older WebView2 versions have no :open selector.
function siteSelectOpen() {
  try { return Boolean($('.site-list select:open')); }
  catch { return Boolean(document.activeElement?.matches('.site-list select')); }
}

function keepSiteFocus(render) {
  const active = document.activeElement?.closest('.site-list [data-act]');
  const same = element => ['act', 'name', 'site', 'path'].every(key => element.dataset[key] === active.dataset[key]);
  render();
  if (active && !active.isConnected) {
    [...document.querySelectorAll('.site-list [data-act]')].find(same)?.focus({ preventScroll: true });
  }
}

let sitesLayout;
function renderSites(live = false) {
  const ov = state.ov;
  const layout = JSON.stringify([ov.sites, ov.php_installed, ov.composer, ov.wpcli,
    ov.services.map(({ name, label, running, exe_ok, port_open }) => [name, label, running, exe_ok, port_open])]);
  if (live && layout === sitesLayout) return;
  sitesLayout = layout;
  closeContextMenu();
  const search = $('#site-search').value.trim().toLocaleLowerCase(preferences.language);
  const filter = $('#site-filter').value;
  const sort = $('#site-sort');
  const grouping = $('#site-grouping');
  sort.value = siteListPrefs.sort || 'name';
  grouping.value = siteListPrefs.grouping || '';
  const cardsView = siteListPrefs.view === 'cards';
  $('#site-view-list').setAttribute('aria-pressed', String(!cardsView && !siteListPrefs.compact));
  $('#site-view-compact').setAttribute('aria-pressed', String(!cardsView && Boolean(siteListPrefs.compact)));
  $('#site-view-cards').setAttribute('aria-pressed', String(cardsView));
  for (const list of document.querySelectorAll('#tab-sites .site-list')) {
    list.classList.toggle('compact-sites', !cardsView && Boolean(siteListPrefs.compact));
    list.classList.toggle('site-grid', cardsView);
  }
  const visible = ov.sites.filter(site => (!filter || site.stack === filter)
    && [site.name, site.domain, site.path, site.template, siteListPrefs.clients?.[site.name]].some(value => value?.toLocaleLowerCase(preferences.language).includes(search)));
  const group = site => grouping.value === 'stack' ? (siteStacks[site.stack] ?? t('proxy'))
    : grouping.value === 'client' ? (siteListPrefs.clients?.[site.name] || t('site_no_client')) : '';
  const pinned = site => siteListPrefs.pinned?.includes(site.name) || false;
  visible.sort((a, b) => Number(pinned(b)) - Number(pinned(a)) ||
    group(a).localeCompare(group(b), preferences.language) ||
    (sort.value === 'recent' ? ((siteListPrefs.recent?.[b.name] ?? 0) - (siteListPrefs.recent?.[a.name] ?? 0)) : 0) ||
    a.name.localeCompare(b.name, preferences.language));
  $('#site-toolbar').hidden = !ov.sites.length;
  const sites = visible.filter(site => !site.local_tool);
  const tools = visible.filter(site => site.local_tool);
  const toolCount = ov.sites.filter(site => site.local_tool).length;
  const siteCount = ov.sites.length - toolCount;
  $('#visible-sites').textContent = siteCount ? t('site_count', { shown: sites.length, total: siteCount }) : '';
  $('#visible-tools').textContent = toolCount ? t('site_count', { shown: tools.length, total: toolCount }) : '';
  renderQuickStart();
  $('#site-progress-slot').innerHTML = state.siteProgress ? siteProgressCard(state.siteProgress) : '';
  const services = new Map(ov.services.map(service => [service.name, service]));
  const apacheStatus = serviceStateInfo(services.get('apache')).label;
  const profOpts = cur => (state.profiles?.profiles ?? []).map(p => `<option value="${esc(p.name)}" ${p.name === (cur || 'default') ? 'selected' : ''}>${esc(localProfileLabel(p))}</option>`).join('');
  const phpOpts = cur => {
    const branches = [...new Set([...ov.php_installed.map(p => p.branch), cur])];
    return branches.map(branch => `<option value="${esc(branch)}" ${branch === cur ? 'selected' : ''}>${esc(branch)}</option>`).join('');
  };
  const renderRow = (s, index, section) => {
    const pending = state.siteProgress?.name === s.name;
    const blocked = pending || Boolean(s.frontend_error);
    const menuId = 'site-menu-' + esc(s.name);
    const managedUpstream = s.dev_service ? services.get('node-' + s.name) : null;
    const service = managedUpstream ? { ...managedUpstream, port_open: s.proxy_listening } : null;
    const dependencies = new Set(s.services);
    if (services.has(s.database_server)) dependencies.add(s.database_server);
    const dependencyStatus = [...dependencies].map(name => serviceStateInfo(services.get(name)).label).find(status => status !== 'running');
    const upstreamStatus = s.dev_service ? serviceStateInfo(service).label : s.proxy && !s.proxy_listening ? 'not_responding' : 'running';
    const stackStatus = apacheStatus !== 'running' ? apacheStatus : dependencyStatus ?? upstreamStatus;
    const siteStatus = pending ? 'working' : s.frontend_error ? 'error' : stackStatus;
    const canStart = !blocked && (apacheStatus !== 'running' || dependencyStatus || s.dev_service && !service?.running);
    const stateClass = siteStatus === 'running' ? 'ok' : siteStatus === 'stopped' ? '' : 'warn';
    const heading = pinned(s) ? t('site_pinned') : group(s);
    const previous = section[index - 1];
    const newGroup = heading && (!previous || heading !== (pinned(previous) ? t('site_pinned') : group(previous)));
    return `${newGroup ? `<h3 class="site-group-title">${esc(heading)}</h3>` : ''}<article class="site-row site-card">
      <div class="site-preview" aria-hidden="true">
        <span class="site-preview-icon">${actionIcon(s.stack === 'python' ? 'terminal' : s.stack === 'js' ? 'code' : 'globe')}</span>
        <span class="site-preview-label">${esc(s.template ? siteTemplateLabel(s.template) : (siteStacks[s.stack] ?? t('proxy')))}</span>
        <span class="site-preview-state ${stateClass}"><span class="dot"></span>${tx(siteStatus)}</span>
      </div>
      <div class="site-card-top">
        <div class="site-identity">
          <div class="site-identity-text">
            <h3>${esc(s.name)} <span class="site-status ${stateClass}"><span class="dot" aria-hidden="true"></span>${tx(siteStatus)}</span></h3>
            <div class="site-address">${blocked ? `<span class="muted small">${esc(s.domain)}</span>` : `<a href="#" data-act="open-url" data-site="${esc(s.name)}" data-url="${esc(s.url)}">${esc(s.domain)}</a>`}
              <span class="site-path muted small" title="${esc(s.path)}">${esc(s.path)}</span></div>
          </div>
        </div>
        <div class="site-actions">
          ${canStart ? `<button class="with-icon sm ghost site-icon-action site-start-icon" data-act="site-start" data-name="${esc(s.name)}" title="${tx('site_start_stack')}" aria-label="${tx('site_start_stack')}">${actionIcon('play')}</button>` : ''}
          ${s.frontend_error && !pending
            ? `<button class="with-icon sm" data-act="site-rebuild" data-name="${esc(s.name)}" data-task>${actionIcon('restart')}${tx('retry_build')}</button>`
            : `<button class="with-icon sm" data-act="open-url" data-site="${esc(s.name)}" data-url="${esc(s.url)}" ${blocked ? 'disabled' : ''}>${actionIcon('open')}${tx(s.template === 'Node-RED' ? 'open_editor' : 'open')}</button>`}
          <button class="with-icon sm ghost site-icon-action" data-act="open-path" data-path="${esc(s.path)}" title="${tx('folder')}" aria-label="${tx('folder')}">${actionIcon('folder')}</button>
          ${siteIconAction('site-terminal', 'terminal', 'site_terminal', s)}
          ${siteIconAction('site-ide', 'code', 'site_ide', s)}
          <button class="sm ghost site-more" data-act="site-more" data-name="${esc(s.name)}" data-menu="${menuId}" aria-controls="${menuId}" aria-expanded="false" title="${tx('actions')}" aria-label="${tx('actions')}" ${pending ? 'disabled' : ''}>${actionIcon('more')}</button>
          <div id="${menuId}" class="site-menu" popover="auto">
            ${s.has_admin ? siteMenuAction('site-open-admin', 'key', 'site_admin_login', s, blocked) : ''}
            ${siteMenuAction('site-details', 'info', 'site_details', s)}
            ${siteMenuAction('site-log', 'log', 'log', s)}
            ${siteMenuAction('site-jobs', 'process', 'site_jobs', s, pending)}
            ${s.sqlite ? siteMenuAction('site-adminer', 'database', 'open_in_adminer', s) : ''}
            ${siteMenuAction('site-check', 'check', 'check', s)}
            ${siteMenuAction('site-pin', pinned(s) ? 'unpin' : 'pin', pinned(s) ? 'site_unpin' : 'site_pin', s)}
            ${siteMenuAction('site-rm', 'delete', 'delete', s, false, true)}
          </div>
        </div>
      </div>
      <div class="site-card-meta">
        <div class="site-runtime">
          ${s.template ? `<span class="badge">${esc(siteTemplateLabel(s.template))}</span>` : ''}
          ${s.php
            ? `<label>PHP <select class="inline" ${pending ? 'disabled' : ''} data-act="site-php" data-name="${esc(s.name)}">${phpOpts(s.php)}</select></label>
               <label>${tx('php_profile')} <select class="inline" ${pending || !state.profiles?.profiles ? 'disabled' : ''} data-act="site-profile" data-name="${esc(s.name)}">${profOpts(s.profile) || `<option>${esc(s.profile || 'default')}</option>`}</select></label>`
            : `<span class="small muted">${esc(siteStacks[s.stack] ?? t('proxy'))}${s.proxy ? ` · :${s.proxy}` : ''}</span>`}
          ${apacheStatus !== 'running' ? `<span class="badge warn">Apache · ${tx(apacheStatus)}</span>` : ''}
          ${[...dependencies].map(name => {
            const label = serviceStateInfo(services.get(name)).label;
            return `<span class="badge ${label === 'running' ? '' : 'warn'}">${esc(services.get(name)?.label ?? name)}${label === 'running' ? '' : ` · ${tx(label)}`}</span>`;
          }).join('')}
          ${s.proxy && !service && !s.proxy_listening ? `<span class="badge warn">${tx('site_proxy_closed')}</span>` : ''}
          ${canStart
            ? `<button type="button" class="with-icon sm ghost" data-act="site-start" data-name="${esc(s.name)}">${actionIcon('play')}${tx('site_start_stack')}</button>` : ''}
          ${service?.running && !blocked ? `<button type="button" class="with-icon sm ghost" data-act="svc" data-name="${esc(service.name)}" data-do="stop">${actionIcon('stop')}${tx('stop')}</button>` : ''}
          ${state.lastReadySite === s.name && siteStatus === 'running' ? `<span class="site-ready small">${tx('site_ready')}</span>` : ''}
        </div>
      </div>
      ${s.frontend_error && !pending ? `<details class="site-build-error"><summary>${tx('frontend_failed')}</summary><div>${esc(s.frontend_error)}</div></details>` : ''}
    </article>`;
  };
  const empty = visible.length || state.siteProgress || quickStartVisible() ? ''
    : quickStartNeeded() ? `<div class="empty"><p>${tx('quick_intro')}</p>
      <button type="button" class="with-icon primary" data-act="quick-open">${actionIcon('download')}${tx('quick_title')}</button></div>`
    : `<p class="empty">${tx(ov.sites.length ? 'sites_no_results' : 'no_sites')}</p>`;
  keepSiteFocus(() => {
    $('#site-list').innerHTML = sites.map(renderRow).join('') || empty;
    $('#local-tool-list').innerHTML = tools.map(renderRow).join('');
  });
  $('#local-tools').hidden = false;
  setBusyUi(state.busy, state.taskTitle);
}

let currentSiteDetails = null;

async function showSiteDetails(name) {
  const details = await call('site_details', { name });
  const dialog = $('#site-details');
  currentSiteDetails = { ...details, name };
  $('#site-details-title').textContent = name;
  const properties = [
    [t('address'), details.url],
    [t('template'), siteTemplateLabel(details.template)],
    [t('version'), details.version],
    ['PHP', details.php],
    [t('proxy'), details.proxy],
    [t('folder'), details.folder],
    [t('site_document_root'), details.document_root !== details.folder ? details.document_root : null],
    [t('site_admin_login'), details.admin_url],
    ['HTTPS', t(details.https ? 'yes' : 'no')],
    [details.wordpress_multisite == null ? '' : 'WordPress Multisite', details.wordpress_multisite == null ? null : t(details.wordpress_multisite ? 'yes' : 'no')],
    ['Node.js', details.node_requirement],
    ['Python', details.python_requirement],
    ['.venv', details.python_venv],
  ];
  const admin = details.admin_url ? `<section class="site-credentials" aria-labelledby="site-credentials-title">
    <div class="head"><h4 id="site-credentials-title">${tx('site_admin_credentials')}</h4>
      <button type="button" class="with-icon sm ghost" data-act="site-login-edit">${actionIcon('edit')}${tx(details.has_login ? 'edit' : 'site_save_login')}</button>
    </div>
    ${details.wordpress_accounts?.length ? `<div class="row">
      <label>${tx('login')} <select id="wordpress-account" class="inline">${details.wordpress_accounts.map(account =>
        `<option>${esc(account)}</option>`).join('')}</select></label>
      <button type="button" class="with-icon sm" data-act="wordpress-login" data-name="${esc(name)}">
        ${actionIcon('key')}${tx('site_admin_login')}</button>
    </div>` : ''}
    ${details.has_login ? `<dl class="site-details-grid">
      <dt>${tx('login')}</dt><dd>${esc(details.username || '—')}</dd>
      <dt>${tx('password')}</dt><dd class="site-password">
        <output id="site-password-value">••••••••</output>
        <button type="button" data-act="site-login-eye" class="with-icon sm ghost" aria-pressed="false"
          title="${tx('show_password')}" aria-label="${tx('show_password')}">${actionIcon('show')}</button>
      </dd>
    </dl>` : `<p class="muted small">${tx('site_login_missing')}</p>`}
    <form id="site-login-form" hidden autocomplete="off">
      <label>${tx('login')}<input id="site-login-username" value="${esc(details.username || '')}" required></label>
      <label>${tx('password')}<input id="site-login-password" type="password" autocomplete="new-password" required></label>
      <div class="row end">
        <button type="button" class="with-icon sm ghost" data-act="site-login-cancel">${actionIcon('close')}${tx('cancel')}</button>
        <button type="submit" class="with-icon sm primary">${actionIcon('save')}${tx('save')}</button>
      </div>
    </form>
  </section>` : '';
  const database = details.database_servers.find(server => server.id === details.database?.server);
  $('#site-details-content').innerHTML = `<dl class="site-details-grid">${properties
    .filter(([, value]) => value).map(([label, value]) => `<dt>${esc(label)}</dt><dd>${esc(value)}</dd>`).join('')}</dl>${admin}
    <label class="site-credentials">${tx('site_client')}<input id="site-client-name" value="${esc(siteListPrefs.clients?.[name] ?? '')}" maxlength="80"></label>
    <details class="site-credentials"><summary>${tx('environment')}</summary>
    <form id="site-runtimes-form">
      ${[['node', 'Node.js', details.node_versions], ['python', 'Python', details.python_versions]].map(([key, label, versions]) => `
        <label>${label}<select name="${key}"><option value="">${tx('system')}</option>${versions.map(version =>
          `<option ${details.runtimes[key] === version ? 'selected' : ''}>${esc(version)}</option>`).join('')}</select></label>`).join('')}
      <button type="submit" class="with-icon">${actionIcon('save')}${tx('save')}</button>
    </form></details>
    ${details.php ? `<details class="site-credentials"><summary>PHP · Xdebug</summary>
      <form id="site-php-options">
        ${['memory_limit', 'upload_max_filesize', 'post_max_size', 'max_execution_time'].map(key =>
          `<label>${key}<input name="${key}" value="${esc(details.php_options[key] ?? '')}" placeholder="${tx('default')}"></label>`).join('')}
        <label>Xdebug <select name="xdebug.mode">
          <option value="">${tx('default')}</option>
          <option value="debug" ${details.php_options['xdebug.mode'] === 'debug' ? 'selected' : ''}>${tx('yes')}</option>
          <option value="off" ${details.php_options['xdebug.mode'] === 'off' ? 'selected' : ''}>${tx('no')}</option>
        </select></label>
        <button type="submit">${tx('save')}</button>
      </form></details>` : ''}
    <details class="site-credentials"><summary>${tx('https_hosts')}</summary>
      <form id="site-domain-form"><label>${tx('address')}<input name="domain" required value="${esc(details.domain)}"></label>
        ${details.cms_domain_editable ? `<label class="check-row"><input type="checkbox" name="updateCms">${tx('site_update_cms_domain')}</label>` : ''}
        <p class="muted small">${tx('site_domain_help')}</p><button type="submit">${tx('save')}</button></form></details>
    <details class="site-credentials"><summary>${tx('database')}${database ? ' · ' + esc(details.database.name) : ''}</summary>
      ${database ? `<p class="muted small">${esc(database.label)} · ${esc(database.host)}:${database.port}</p>` : ''}
      <form id="site-database-form">
        <label>${tx('database_server')}<select name="server"><option value="">—</option>
          ${details.database_servers.map(item => `<option value="${esc(item.id)}" ${item.id === details.database?.server ? 'selected' : ''}>${esc(item.label)}</option>`).join('')}</select></label>
        <label>${tx('database')}<input name="name" maxlength="128" value="${esc(details.database?.name ?? '')}"></label>
        <button type="submit">${tx('save')}</button>
      </form>
      ${database ? `<div class="row section-actions">
        <button type="button" data-act="db-adminer" data-id="${esc(database.id)}" data-database="${esc(details.database.name)}">Adminer</button>
        <button type="button" data-act="site-db-env" data-name="${esc(name)}">${tx('site_db_env')}</button>
        <button type="button" data-act="site-db-env" data-name="${esc(name)}" data-password>${tx('site_db_env_password')}</button>
        ${database.local ? `<button type="button" data-act="site-db-backup" data-name="${esc(name)}">${tx('site_db_backup')}</button>` : ''}
      </div>` : ''}
      ${database?.local && details.database_backups.length ? `<form id="site-database-restore" class="site-credentials">
        <label>${tx('site_db_backup')}<select name="backup">${details.database_backups.map(file => `<option>${esc(file)}</option>`).join('')}</select></label>
        <label>${tx('new_db_name')}<input name="newDatabase" required pattern="[A-Za-z0-9_]+" maxlength="63"></label>
        <button type="submit">${tx('site_db_restore')}</button>
      </form>` : ''}
    </details>
    <details class="site-credentials"><summary>${tx('site_stack_profiles')}</summary>
      <form id="site-stack-form">
        <label>${tx('name')}<input name="profile" maxlength="80" list="site-stack-list" required></label>
        <datalist id="site-stack-list">${details.stacks.map(name => `<option value="${esc(name)}"></option>`).join('')}</datalist>
        <fieldset><legend>${tx('services')}</legend>
          ${(state.ov?.services ?? []).filter(service => !service.site_service && service.name !== 'apache').map(service =>
            `<label class="check-row"><input name="services" type="checkbox" value="${esc(service.name)}" ${details.services.includes(service.name) ? 'checked' : ''}>${esc(service.label)}</label>`).join('')}
        </fieldset>
        <div class="row"><button name="operation" value="save" type="submit">${tx('save')}</button>
          <button name="operation" value="apply" type="submit">${tx('apply')}</button></div>
      </form></details>
    <details class="site-credentials"><summary>${tx('site_transfer')}</summary>
      <p class="muted small">${tx('site_transfer_help')}</p>
      <button type="button" data-act="site-export" data-name="${esc(name)}">${tx('site_export')}</button>
      <form id="site-import-form">
        <label>${tx('site_import')}<input type="file" id="site-import-file" accept=".json,application/json" required></label>
        <button type="submit">${tx('apply')}</button>
      </form>
    </details>`;
  $('#site-runtimes-form').addEventListener('submit', async event => {
    event.preventDefault();
    const form = event.currentTarget;
    const runtimes = Object.fromEntries([...new FormData(form)].filter(([, value]) => value));
    try { await call('site_runtimes_save', { name, runtimes }); toast(t('saved')); }
    catch (_) { /* call() displays the error. */ }
  });
  const saveDetail = (selector, action, values) => $(selector)?.addEventListener('submit', async event => {
    event.preventDefault();
    const button = event.submitter;
    if (button) button.disabled = true;
    try {
      const request = values(new FormData(event.currentTarget), button?.value);
      await call(typeof action === 'function' ? action(button?.value) : action, { name, ...request });
      toast(t('saved'));
      await refresh();
      if ($('#site-details').open && currentSiteDetails?.name === name) await showSiteDetails(name);
    } catch (_) { /* call() displays the error. */ }
    finally { if (button) button.disabled = false; }
  });
  saveDetail('#site-php-options', 'site_php_options', fields => ({ options: Object.fromEntries(fields) }));
  saveDetail('#site-domain-form', 'site_domain_save', fields => ({ domain: fields.get('domain'), updateCms: fields.has('updateCms') }));
  saveDetail('#site-stack-form', operation => operation === 'apply' ? 'site_stack_apply' : 'site_stack_save',
    (fields, operation) => operation === 'apply' ? { profile: fields.get('profile') }
      : { profile: fields.get('profile'), services: fields.getAll('services') });
  saveDetail('#site-database-form', 'site_database_save', fields => ({
    database: fields.get('server') ? { server: fields.get('server'), name: fields.get('name').trim() } : null,
  }));
  saveDetail('#site-database-restore', 'site_database_restore', fields => ({
    backup: fields.get('backup'), newDatabase: fields.get('newDatabase'),
  }));
  $('#site-import-form').addEventListener('submit', async event => {
    event.preventDefault();
    const file = $('#site-import-file').files[0];
    if (!file || file.size > 256 * 1024) { toast(t('site_import_invalid'), true); return; }
    const submit = event.submitter;
    submit.disabled = true;
    try {
      await call('site_import', { name, data: await file.text() });
      await refresh();
      if ($('#site-details').open && currentSiteDetails?.name === name) await showSiteDetails(name);
      toast(t('saved'));
    } catch (_) { /* call() displays the error. */ }
    finally { submit.disabled = false; }
  });
  $('#site-client-name').addEventListener('change', event => {
    siteListPrefs.clients = { ...siteListPrefs.clients, [name]: event.target.value.trim() };
    saveSiteList();
    renderSites();
  });
  $('#site-login-form')?.addEventListener('submit', saveSiteLogin);
  if (!dialog.open) dialog.showModal();
}

async function toggleSitePassword(button) {
  const details = currentSiteDetails;
  if (!details) return;
  const visible = button.getAttribute('aria-pressed') === 'true';
  const output = $('#site-password-value');
  let password = '••••••••';
  if (!visible) {
    button.disabled = true;
    try {
      const login = await call('site_login_get', { name: details.name });
      if (!login || currentSiteDetails !== details || !$('#site-details').open) return;
      password = login.password;
    } finally { button.disabled = false; }
  }
  output.textContent = password;
  button.setAttribute('aria-pressed', String(!visible));
  button.setAttribute('aria-label', t('toggle_password'));
  button.title = t('toggle_password');
  button.innerHTML = actionIcon(visible ? 'show' : 'hide');
}

async function saveSiteLogin(event) {
  event.preventDefault();
  const details = currentSiteDetails;
  if (!details) return;
  const submit = event.submitter;
  submit.disabled = true;
  try {
    await call('site_login_save', { name: details.name, login: {
      username: $('#site-login-username').value.trim(),
      password: $('#site-login-password').value,
    } });
    if (currentSiteDetails === details && $('#site-details').open) await showSiteDetails(details.name);
  } catch (_) {
    // call() shows the error next to the dialog.
  } finally { submit.disabled = false; }
}

$('#site-details').addEventListener('close', () => {
  if ($('#site-details').open) return;
  currentSiteDetails = null;
  $('#site-details-content').replaceChildren();
});

function siteProgressCard(progress) {
  const phases = progress.phase === 'register' ? ['register'] : ['dependencies', 'database', 'frontend'];
  const current = phases.indexOf(progress.phase);
  return `<section class="card site-progress" aria-live="polite">
    <div class="row"><strong>${esc(progress.name)}</strong>
      <button class="with-icon sm ghost" data-act="site-open-log">${actionIcon('log')}${tx('journal')}</button>
    </div>
    <ol>${phases.map((phase, i) => `<li ${i === current ? 'aria-current="step"' : ''} class="${i < current ? 'complete' : ''}"><i aria-hidden="true"></i>${tx('phase_' + phase)}</li>`).join('')}</ol>
  </section>`;
}

function renderProjectProcesses(site) {
  const rows = state.ov.services.filter(service => service.name === 'node-' + site.name || service.name.startsWith('job-' + site.name + '.'));
  $('#site-job-list').innerHTML = rows.map(service => `<div class="row">
    <strong>${esc(service.label)}</strong> ${serviceState(service)}
    <button class="with-icon sm" data-act="svc" data-name="${esc(service.name)}" data-do="${service.running ? 'stop' : 'start'}">${actionIcon(service.running ? 'stop' : 'play')}${tx(service.running ? 'stop' : 'start')}</button>
    <button class="with-icon sm ghost" data-act="svc-log" data-name="${esc(service.name)}">${actionIcon('log')}${tx('log')}</button>
  </div>`).join('');
}

function openProjectProcesses(name) {
  const site = state.ov.sites.find(entry => entry.name === name);
  if (!site) return;
  const dialog = $('#site-processes');
  dialog.dataset.site = name;
  $('#site-jobs-config').value = Object.entries(site.jobs ?? {}).map(([job, command]) => job + '=' + command).join('\n');
  renderProjectProcesses(site);
  dialog.showModal();
}

$('#site-jobs-form').addEventListener('submit', async event => {
  event.preventDefault();
  const input = $('#site-jobs-config');
  const entries = input.value.split('\n').map(line => line.trim()).filter(Boolean)
    .map(line => line.match(/^([a-z0-9-]+)\s*=\s*(.+)$/));
  if (entries.some(line => !line) || new Set(entries.map(line => line[1])).size !== entries.length) {
    toast(t('site_jobs_invalid'), true);
    return;
  }
  const submit = event.currentTarget.querySelector('[type=submit]');
  submit.disabled = true;
  try {
    await call('site_jobs_save', {
      name: $('#site-processes').dataset.site,
      jobs: Object.fromEntries(entries.map(line => [line[1], line[2]])),
    });
    await refresh();
    toast(t('saved'));
  } catch (_) {
    // call() displays the error.
  } finally {
    submit.disabled = false;
  }
});

let logView;
let logRequest = 0;
let logText = '';
function openLogViewer(name, isSite) {
  const sources = isSite ? [
    { source: 'error', name, label: t('site_log_errors') },
    { source: 'access', name, label: t('site_log_access') },
    ...state.ov.services.filter(s => s.name === 'node-' + name || s.name.startsWith('job-' + name + '.'))
      .map(s => ({ source: 'service', name: s.name, label: s.label })),
  ] : [{ source: 'service', name, label: state.ov.services.find(s => s.name === name)?.label || name }];
  logView = sources;
  logText = '';
  $('#log-search').value = '';
  $('#log-source').replaceChildren(...sources.map((item, index) => new Option(item.label, index)));
  if (!$('#log-viewer').open) $('#log-viewer').showModal();
  loadLogView();
}

function renderLogView() {
  const output = $('#log-content');
  const search = $('#log-search').value.trim().toLowerCase();
  const errors = $('#log-errors').checked;
  const lines = logText.split('\n').filter(line => (!search || line.toLowerCase().includes(search)) &&
    (!errors || /\b(?:error|failed|fatal|exception)\b|\s[45]\d\d\s/i.test(line)));
  renderConsole(output, lines.join('\n') || t('log_no_entries'));
  if ($('#log-follow').checked) output.scrollTop = output.scrollHeight;
}

async function loadLogView() {
  if (!$('#log-viewer').open) return;
  const request = ++logRequest;
  const source = logView[$('#log-source').selectedIndex];
  try {
    const text = await invoke('log_tail', { name: source.name, source: source.source });
    if (request === logRequest && $('#log-viewer').open) { logText = text; renderLogView(); }
  } catch (error) {
    if (request === logRequest && $('#log-viewer').open) $('#log-content').textContent = String(error);
  }
}
$('#log-source').addEventListener('change', loadLogView);
$('#log-search').addEventListener('input', renderLogView);
$('#log-errors').addEventListener('change', renderLogView);
$('#log-follow').addEventListener('change', loadLogView);
setInterval(() => { if ($('#log-follow').checked) loadLogView(); }, 1500);

function updateAttachOptions() {
  const mode = $('#attach-mode').value;
  const php = $('#attach-php');
  php.required = mode === 'php';
  php.disabled = mode !== 'php';
  $('#attach-php-option').hidden = mode !== 'php';
  $('#attach-proxy-options').hidden = mode !== 'proxy';
  $('#attach-port').required = mode === 'proxy' && !$('#attach-command').value.includes('{port}');
}

function openProjectAttachment() {
  $('#attach-form').reset();
  $('#attach-candidates-field').hidden = true;
  $('#attach-status').textContent = '';
  const overview = state.ov;
  const php = overview?.php_installed ?? [];
  $('#attach-php').replaceChildren(...php.map(version => new Option(version.version, version.branch)));
  if (overview?.php_default) $('#attach-php').value = overview.php_default;
  updateAttachOptions();
  $('#attach-project').showModal();
}

async function discoverProjects() {
  const status = $('#attach-status');
  status.textContent = t('loading');
  try {
    const candidates = await invoke('site_discover');
    if (!$('#attach-project').open || $('#attach-path').value) return;
    status.textContent = t(candidates.length ? 'attach_discover_choose' : 'attach_discover_empty');
    if (!candidates.length) return;
    const list = $('#attach-candidates');
    list.replaceChildren(new Option(t('attach_discover_choose'), ''), ...candidates.map(path => new Option(path, path)));
    $('#attach-candidates-field').hidden = false;
    list.focus();
  } catch (error) {
    status.textContent = t(String(error));
  }
}

$('#attach-candidates').addEventListener('change', event => {
  if (!event.target.value) return;
  $('#attach-path').value = event.target.value;
  detectProjectAttachment();
});

async function detectProjectAttachment() {
  const path = $('#attach-path').value.trim();
  const status = $('#attach-status');
  if (!$('#attach-path').reportValidity()) return;
  try {
    const project = await invoke('site_detect', { path });
    if (!$('#attach-project').open || $('#attach-path').value.trim() !== path) return;
    $('#attach-name').value = project.name;
    $('#attach-domain').value = project.name ? project.name + '.test' : '';
    $('#attach-root').value = project.docroot;
    $('#attach-mode').value = project.mode;
    $('#attach-command').value = project.dev_command;
    status.textContent = t('attach_detected', { stack: project.recipe || project.mode });
    updateAttachOptions();
  } catch (error) {
    if ($('#attach-path').value.trim() === path) status.textContent = t(String(error));
  }
}

$('#attach-mode').addEventListener('change', updateAttachOptions);
$('#attach-command').addEventListener('input', updateAttachOptions);
$('#attach-form').addEventListener('submit', async event => {
  event.preventDefault();
  const form = event.currentTarget;
  const submit = form.querySelector('[type=submit]');
  const mode = $('#attach-mode').value;
  const project = {
    name: $('#attach-name').value.trim(),
    path: $('#attach-path').value.trim(),
    domain: $('#attach-domain').value.trim(),
    docroot: $('#attach-root').value.trim(),
    php: mode === 'php' ? $('#attach-php').value : '',
    proxy: mode === 'proxy' && $('#attach-port').value ? $('#attach-port').valueAsNumber : null,
    dev_command: mode === 'proxy' ? $('#attach-command').value.trim() || null : null,
  };
  submit.disabled = true;
  try {
    await invoke('site_attach', { title: t('attach_project'), site: project });
    $('#attach-project').close();
  } catch (error) {
    $('#attach-status').textContent = t(String(error));
  } finally {
    submit.disabled = state.busy;
  }
});

function toggleSiteMenu(button) {
  const menu = document.getElementById(button.dataset.menu);
  if (menu.matches(':popover-open')) {
    menu.hidePopover();
    return;
  }
  menu.showPopover();
  const rect = button.getBoundingClientRect();
  const left = Math.max(8, rect.right - menu.offsetWidth);
  const top = rect.bottom + menu.offsetHeight + 12> window.innerHeight
    ? Math.max(8, rect.top - menu.offsetHeight - 5)
    : rect.bottom + 5;
  menu.style.left = left + 'px';
  menu.style.top = top + 'px';
  button.setAttribute('aria-expanded', 'true');
  menu.querySelector('button').focus();
  menu.addEventListener('toggle', function onToggle(event) {
    if (event.newState === 'closed') {
      button.setAttribute('aria-expanded', 'false');
      if (menu.contains(document.activeElement)) button.focus();
      menu.removeEventListener('toggle', onToggle);
    }
  });
}

function databaseLabels(services) {
  for (const opt of $('#ns-laravel-db').options) {
    if (opt.value === 'sqlite') continue;
    opt.dataset.base ??= opt.textContent;
    const label = opt.dataset.i18n ? t(opt.dataset.i18n) : opt.dataset.base;
    const installed = services.some(s => s.name === opt.value || opt.value === 'mariadb' && s.name === 'mysql');
    opt.textContent = label + (installed ? ' ✓ ' + t('installed') : ' ○ ' + t('not_installed'));
  }
}

async function prepareDatabase(id) {
  if (id === 'sqlite') return true;
  const dialog = $('#db-prepare');
  const edit = $('#db-edit');
  const proceed = $('#db-proceed');
  const label = id === 'mariadb' ? 'MariaDB' : $('#ns-laravel-db').selectedOptions[0].dataset.base;
  const [change, installText, retry, question] = ({
    ru: ['Изменить параметры', 'Установить и продолжить', 'Повторить', 'Установить службу и продолжить создание сайта?'],
    et: ['Muuda seadeid', 'Paigalda ja jätka', 'Proovi uuesti', 'Kas paigaldada teenus ja jätkata saidi loomist?'],
  })[preferences.language] ?? ['Change settings', 'Install and continue', 'Retry', 'Install this service and continue creating the site?'];
  $('#db-prepare-name').textContent = label;
  edit.textContent = change;
  let install = false;
  while (true) {
    $('#db-prepare-actions').hidden = true;
    $('#db-prepare-status').textContent = t('working');
    dialog.returnValue = '';
    dialog.showModal();
    dialog.oncancel = event => event.preventDefault();
    try {
      if (await invoke('prepare_site_database', { id, install })) {
        dialog.close();
        void refresh();
        return true;
      }
      install = true;
      $('#db-prepare-status').textContent = label + ': ' + t('not_installed') + '. ' + question;
      proceed.textContent = installText;
    } catch (error) {
      $('#db-prepare-status').textContent = String(error);
      proceed.textContent = retry;
    } finally {
      dialog.oncancel = null;
    }
    $('#db-prepare-actions').hidden = false;
    edit.focus();
    const next = await new Promise(resolve => {
      edit.onclick = () => dialog.close('edit');
      proceed.onclick = () => dialog.close('continue');
      dialog.onclose = () => resolve(dialog.returnValue);
    });
    dialog.onclose = null;
    if (next !== 'continue') {
      $('#ns-laravel-db').focus();
      return false;
    }
  }
}

// Set while a new site is being created; the form is kept if the task fails.
let newSiteRunning = false;
let newSiteDraft = false;

function newSiteError(message = '') {
  $('#ns-error').textContent = message;
  $('#ns-error').hidden = !message;
}

async function openNewSite(template) {
  const ov = state.ov;
  newSiteError();
  if (newSiteDraft && !template) {
    newSiteDraft = false;
    databaseLabels(ov.services);
    $('#newsite').showModal();
    return;
  }
  newSiteDraft = false;
  await loadTemplates();
  if (!state.profiles) await loadProfiles();
  $('[name="ns-mode"][value="quick"]').checked = true;
  $('[name="ns-language"][value="all"]').checked = true;
  $('#ns-template').innerHTML = '';
  $('#ns-version').dataset.template = '';
  $('#ns-vars-label').open = false;
  $('#ns-admin-create').checked = true;
  $('#ns-admin-username').value = 'admin';
  $('#ns-admin-email').value = '';
  $('#ns-admin-password').value = '';
  $('#ns-php').innerHTML = ov.php_installed.map((p) => `<option value="${esc(p.branch)}" ${p.branch === ov.php_default ? 'selected' : ''}>PHP ${esc(p.branch)} (${esc(p.version)})</option>`).join('');
  $('#ns-name').value = '';
  $('#ns-vars').value = '';
  $('#ns-keep').checked = false;
  $('[name="laravel-stack"][value="blade"]').checked = true;
  databaseLabels(ov.services);
  $('#ns-laravel-db').value = 'sqlite';
  $('#ns-laravel-build').checked = true;
  $('#ns-next-language').value = 'ts';
  $('#ns-next-router').value = 'app';
  $('#ns-next-tailwind').checked = true;
  updateNsCatalog();
  if (template) {
    $('#ns-template').value = template;
    updateNsHints();
  }
  $('#newsite').showModal();
}

const localTools = { 'node-red': 'Node-RED', 'webhook-inspector': 'Webhook Inspector', mockoon: 'Mockoon', playwright: 'Playwright' };
const fixedSetupTemplates = new Set(['astro', ...Object.keys(localTools)]);
const blankTemplates = new Set(['blank', 'blank-html', 'blank-js', 'blank-python']);
const templateVersions = {
  wagtail: [['7.4', '7.4 LTS'], ['8', '8.x']],
  prestashop: [['8.2', '8.2'], ['9', '9.x']],
};

function updateNsCatalog() {
  const blank = $('[name="ns-mode"]:checked').value === 'blank';
  const language = $('[name="ns-language"]:checked').value;
  const select = $('#ns-template');
  const previous = select.value;
  $('#ns-languages').hidden = blank;
  $('#ns-template-label').textContent = t(blank ? 'project_base' : 'template');
  const recipes = (state.templates || []).filter((recipe) => blank
    ? blankTemplates.has(recipe.name)
    : !blankTemplates.has(recipe.name) && (language === 'all' || recipe.language === language));
  select.replaceChildren(...recipes.map((recipe) =>
    new Option(recipe.name === 'blank' ? 'PHP' : recipe.label, recipe.name)));
  if (recipes.some((recipe) => recipe.name === previous)) select.value = previous;
  updateNsHints();
}

function updateNsAdmin() {
  const enabled = !$('#ns-admin').hidden && $('#ns-admin-create').checked;
  $('#ns-admin-fields').hidden = !enabled;
  $('#ns-admin-fields').querySelectorAll('input').forEach((input) => {
    input.disabled = !enabled;
    input.required = enabled;
  });
}

function updateNsPath() {
  const name = $('#ns-name').value || ('<' + t('site_name_placeholder') + '>');
  $('#ns-path').textContent = `${t('folder')}: ${state.ov.projects_dir}\\${name}   ${t('address')}: ${name}.test`;
}

function updateNsHints() {
  const recipe = (state.templates || []).find((x) => x.name === $('#ns-template').value);
  if (!recipe) return;
  $('#ns-desc').textContent = templateDescription(recipe);
  const laravel = recipe.name === 'laravel';
  const nextjs = recipe.name === 'nextjs';
  $('#ns-laravel').hidden = !laravel;
  $('#ns-nextjs').hidden = !nextjs;
  $('#ns-vars-label').hidden = laravel || nextjs || fixedSetupTemplates.has(recipe.name) || blankTemplates.has(recipe.name);
  $('#ns-php-options').hidden = !recipe.uses_php;
  $('#ns-php').disabled = !recipe.uses_php;
  const version = $('#ns-version');
  const versions = templateVersions[recipe.name];
  $('#ns-version-label').hidden = !versions;
  if (version.dataset.template !== recipe.name) {
    version.replaceChildren(...(versions || []).map(([value, label]) =>
      new Option(value === '8' || value === '9' ? t('latest_branch', { version: label }) : label, value)));
    if (recipe.name === 'prestashop') version.value = '9';
    version.dataset.template = recipe.name;
  }
  $('#ns-admin').hidden = !['django', 'wagtail'].includes(recipe.name);
  updateNsAdmin();
  updateSitePhpHint(true);
  const profs = (state.profiles && state.profiles.profiles) || [];
  $('#ns-profile').innerHTML = profs.map((p) => `<option value="${esc(p.name)}">${esc(localProfileLabel(p))}</option>`).join('');
  $('#ns-profile').value = profs.some((p) => p.name === recipe.profile) ? recipe.profile : 'default';
  $('#ns-profile').disabled = !recipe.uses_php;
  updateNsPath();
}

function updateSitePhpHint(selectCompatible = false) {
  const php = $('#ns-php');
  const hint = $('#ns-laravel-php');
  const starterKit = $('[name="laravel-stack"]:checked').value !== 'blade';
  $('#ns-laravel-build-option').hidden = starterKit;
  $('#ns-laravel-build-hint').textContent = starterKit
    ? t('build_automatic')
    : t('build_requires_node');
  const template = $('#ns-template').value;
  const requiresPhp83 = template === 'sylius' || template === 'laravel' && starterKit;
  const accepts = (value) => {
    const [major, minor] = value.split('.').map(Number);
    const branch = major * 10 + minor;
    if (template === 'prestashop') return $('#ns-version').value === '9'
      ? branch>= 81 && branch <= 85
      : branch>= 72 && branch <= 81;
    if (template === 'opencart') return branch>= 81;
    return !requiresPhp83 || branch>= 83;
  };
  for (const option of php.options) option.disabled = !php.disabled && !accepts(option.value);
  if (selectCompatible && !php.disabled && !accepts(php.value)) {
    const candidate = [...php.options].reverse().find((option) => !option.disabled);
    if (candidate) php.value = candidate.value;
  }
  let problem = '';
  if (!php.disabled) {
    if (!php.options.length) problem = t('install_php_first');
    else if (!accepts(php.value)) {
      if (template === 'prestashop') problem = t($('#ns-version').value === '9' ? 'prestashop_php9' : 'prestashop_php8');
      else if (template === 'opencart') problem = t('opencart_php');
      else problem = t('requires_php');
    }
  }
  hint.textContent = problem;
  hint.hidden = !problem;
  php.setCustomValidity(problem);
  $('#newsite-form button[type=submit]').disabled = Boolean(problem);
  if (problem) php.setAttribute('aria-describedby', hint.id);
  else php.removeAttribute('aria-describedby');
}

// ---------- PHP profiles ----------
async function loadProfiles() {
  try { state.profiles = await invoke('php_profiles'); } catch (e) { state.profiles = { error: String(e) }; }
  if (environmentVisible('php')) renderEnvironment();
  if (state.tab === 'sites' && state.ov) renderSites();
}

function localProfileLabel(profile) {
  return profile.name === 'default' && [t('default_profile', {}, 'en'), t('default_profile', {}, 'ru')].includes(profile.label)
    ? t('default_profile')
    : (profile.label || profile.name);
}

function siteTemplateLabel(label) {
  const legacyBlankLabel = '\u041f\u0443\u0441\u0442\u043e\u0439 PHP-\u0441\u0430\u0439\u0442';
  return label === 'Blank PHP site' || label === legacyBlankLabel ? t('blank_template') : label;
}

function templateDescription(recipe) {
  switch (recipe.name) {
    case 'blank': return t('blank_template_help');
    case 'blank-html': return t('blank_html_help');
    case 'blank-js': return t('blank_js_help');
    case 'node-red': return t('node_red_help');
    case 'webhook-inspector': return t('webhook_inspector_help');
    case 'mockoon': return t('mockoon_help');
    case 'playwright': return t('playwright_help');
    case 'blank-python': return t('blank_python_help');
    case 'payload': return t('payload_help');
    case 'opencart': return t('opencart_help');
    case 'laravel': return t('laravel_template_help');
    case 'nextjs': return t('nextjs_template_help');
    case 'sylius': return t('sylius_template_help');
    case 'prestashop':
    case 'wordpress':
    case 'drupal': return t('cms_template_help', { name: recipe.label });
    case 'django': return t('django_template_help');
    case 'wagtail': return t('wagtail_template_help');
    case 'fastapi': return t('fastapi_template_help');
    case 'symfony':
    case 'symfony-web': return t('symfony_template_help');
    case 'grav': return t('grav_template_help');
    case 'astro': return t('astro_template_help');
    case 'react':
    case 'vue': return t('vite_template_help', { name: recipe.label });
    default: return recipe.description;
  }
}

function profilesCard() {
  const pr = state.profiles;
  if (!pr) return `<div class="card"><h4>${tx('php_profiles')}</h4><p class="muted">${tx('loading')}</p></div>`;
  if (pr.error) return `<div class="card"><h4>${tx('php_profiles')}</h4><p class="muted">${esc(pr.error)}</p></div>`;
  const rows = pr.profiles.map((p) => `<tr>
      <td><span class="tag">${esc(localProfileLabel(p))}</span><span class="muted small">${esc(p.name)}</span></td>
      <td class="muted small">${tx('profile_counts', { extensions: p.extensions.length, settings: p.ini_text ? p.ini_text.split('\n').length : 0 })}${p.sites.length ? '<br>' + tx('sites') + ': ' + esc(p.sites.join(', ')) : ''}</td>
      <td class="actions"><button class="with-icon sm" data-act="pp-edit" data-name="${esc(p.name)}">${actionIcon('edit')}${tx('edit')}</button>
        <button class="with-icon sm" data-act="pp-dup" data-name="${esc(p.name)}">${actionIcon('copy')}${tx('duplicate')}</button>
        ${p.name === 'default' ? '' : `<button class="with-icon sm danger" data-act="pp-del" data-name="${esc(p.name)}">${actionIcon('delete')}${tx('delete')}</button>`}</td></tr>`).join('');
  return `<div class="card"><div class="head" style="margin-bottom:8px"><h4 style="margin:0">${tx('php_profiles')}</h4><button class="with-icon sm primary" data-act="pp-new">${actionIcon('add')}${tx('new_profile')}</button></div>
    <p class="muted small">${tx('profiles_help')}</p>
    <div class="table-scroll"><table><thead><tr><th>${tx('profile')}</th><th>${tx('profile_contents')}</th><th><span class="sr-only">${tx('actions')}</span></th></tr></thead><tbody>${rows}</tbody></table></div></div>`;
}

function openProfileDialog(src, isNew) {
  const pr = state.profiles;
  if (!pr || pr.error) { toast(t('profiles_not_loaded'), true); return; }
  $('#pp-title').textContent = isNew ? (src ? t('duplicate_profile') : t('new_profile')) : t('profile') + ': ' + localProfileLabel(src);
  $('#pp-existing').value = isNew ? '' : src.name;
  $('#pp-name').value = isNew ? '' : src.name;
  $('#pp-name').readOnly = !isNew;
  $('#pp-label').value = src ? (isNew ? (src.label ? src.label + ' (' + t('copy_suffix') + ')' : '') : src.label) : '';
  $('#pp-ini').value = src ? src.ini_text : '';
  const chosen = new Set(src ? src.extensions : []);
  const avail = new Set(pr.branches.flatMap((b) => b.available));
  const all = [...new Set([...avail, ...chosen])].filter((e) => !pr.base_extensions.includes(e)).sort();
  $('#pp-exts').innerHTML = all.length ? all.map((e) => `<label class="chip ${avail.has(e) ? '' : 'off'}" title="${avail.has(e) ? '' : t('extension_unavailable')}"><input type="checkbox" value="${esc(e)}" ${chosen.has(e) ? 'checked' : ''}> ${esc(e)}</label>`).join('') : `<span class="muted small">${tx('no_extra_extensions')}</span>`;
  $('#pp-note').textContent = t('base_extensions', { list: pr.base_extensions.join(', ') });
  $('#phpprofile').showModal();
}

const popularExtensions = ['imagick', 'redis', 'xdebug', 'apcu'];
let extensionLookup;

function renderPopularExtensions(branch) {
  const available = state.profiles.branches.find(b => b.branch === branch)?.available ?? [];
  $('#pe-popular').innerHTML = popularExtensions.map(name => available.includes(name)
    ? `<span class="badge ok">${actionIcon('check')}${name} <span class="sr-only">${tx('installed')}</span></span>`
    : `<button class="with-icon sm" data-act="pecl-install" data-extension="${name}" aria-label="${tx('install')} · ${tx('extension_for_php', { name, version: branch })}">${actionIcon('download')}${name}</button>`
  ).join('');
}

async function installExtension(name, branch) {
  if (state.busy) return;
  await call('run_task', { title: t('extension_for_php', { name, version: branch }), args: ['php', 'ext', 'install', name, '--php', branch] });
  $('#phpext').close();
}

async function checkExtensionBuild(name, branch) {
  if (extensionLookup || state.busy) return;
  const request = {};
  extensionLookup = request;
  const status = $('#pe-status');
  const alternatives = $('#pe-alternatives');
  const buttons = [...document.querySelectorAll('#phpext [data-act="pecl-install"]')];
  status.className = 'muted small';
  status.textContent = t('checking_pecl');
  alternatives.replaceChildren();
  buttons.forEach(button => { button.disabled = true; });
  try {
    const branches = await invoke('php_ext_builds', { extension: name, branch }).catch(() => null);
    if (extensionLookup !== request || !$('#phpext').open) return;
    if (branches?.includes(branch)) {
      status.textContent = '';
      await installExtension(name, branch);
      return;
    }
    status.textContent = branches ? t('pecl_no_build', { name, branch }) : t('pecl_check_failed');
    if (branches?.length) {
      alternatives.innerHTML = branches.map(version => {
        const label = tx('extension_for_php', { name, version });
        const installed = state.profiles.branches.find(b => b.branch === version)?.available.includes(name);
        return installed
          ? `<span class="badge ok">${label} · ${tx('installed')}</span>`
          : `<button class="with-icon sm" data-act="pecl-alternative" data-extension="${esc(name)}" data-branch="${esc(version)}" aria-label="${tx('install')} · ${label}">${actionIcon('download')}${tx('install')} · PHP ${esc(version)}</button>`;
      }).join('');
    }
  } finally {
    if (extensionLookup === request) {
      extensionLookup = null;
      buttons.forEach(button => { button.disabled = false; });
    }
  }
}

function renderExtCheckboxes() {
  const branch = $('#pe-name').dataset.branch;
  const available = state.profiles.branches.find(b => b.branch === branch)?.available ?? [];
  const profile = state.profiles.profiles.find(p => p.name === $('#pe-profile').value);
  const base = new Set(state.profiles.base_extensions);
  const enabled = new Set(profile?.extensions ?? []);
  $('#pe-list').innerHTML = available.length ? available.map(extension =>
    `<label class="chip"><input type="checkbox" value="${esc(extension)}"
      ${base.has(extension) || enabled.has(extension) ? 'checked' : ''}
      ${base.has(extension) || !profile ? 'disabled' : ''}> <span>${esc(extension)}</span></label>`
  ).join('') : `<span class="muted small">${tx('no_data')}</span>`;
  $('#pe-save').disabled = !profile || !available.some(extension => !base.has(extension));
}

async function openExtDialog(branch) {
  if (!state.profiles || state.profiles.error) await loadProfiles();
  if (!state.profiles || state.profiles.error) {
    toast(t('profiles_not_loaded'), true);
    return;
  }
  const b = state.profiles.branches.find(x => x.branch === branch);
  $('#pe-title').textContent = t('php_extensions') + ' ' + branch + (b ? ' (' + b.version + ')' : '');
  $('#pe-profile').innerHTML = state.profiles.profiles.map(p =>
    `<option value="${esc(p.name)}" ${p.name === 'default' ? 'selected' : ''}>${esc(localProfileLabel(p))}</option>`
  ).join('');
  extensionLookup = null;
  $('#pe-name').value = '';
  $('#pe-name').dataset.branch = branch;
  $('#pe-status').textContent = '';
  $('#pe-alternatives').replaceChildren();
  $('#phpext [data-act="pecl-install"]:not([data-extension])').disabled = false;
  renderPopularExtensions(branch);
  renderExtCheckboxes();
  $('#phpext').showModal();
}

async function saveExtCheckboxes() {
  const profile = state.profiles.profiles.find(p => p.name === $('#pe-profile').value);
  if (!profile) return;
  const editable = [...document.querySelectorAll('#pe-list input:not(:disabled)')];
  const visible = new Set(editable.map(input => input.value));
  const extensions = profile.extensions.filter(extension => !visible.has(extension));
  extensions.push(...editable.filter(input => input.checked).map(input => input.value));
  $('#pe-save').disabled = true;
  $('#pe-profile').disabled = true;
  editable.forEach(input => { input.disabled = true; });
  try {
    await call('php_profile_save', { name: profile.name, label: profile.label, iniText: profile.ini_text, extensions });
    await loadProfiles();
    $('#phpext').close();
    toast(t('profile_saved') + ' ' + t('apache_restarted'));
  } finally {
    $('#pe-save').disabled = false;
    $('#pe-profile').disabled = false;
    editable.forEach(input => { input.disabled = false; });
  }
}

// ---------- PHP and tools ----------
async function loadPhpRemote() {
  try { state.phpRemote = await invoke('php_remote'); }
  catch (e) { state.phpRemote = { error: String(e) }; }
  if (environmentVisible('php')) renderEnvironment();
}
async function loadHttps() {
  try { state.https = await invoke('https_status'); } catch { state.https = null; }
  if (environmentVisible('network')) renderEnvironment();
}

function renderPhp() {
  const ov = state.ov;
  if (!ov) return;
  const remote = state.phpRemote;
  const installed = new Map(ov.php_installed.map(php => [php.branch, php.version]));
  const versions = Array.isArray(remote) ? [...remote] : [];
  const known = new Set(versions.map(php => php.branch));
  for (const branch of installed.keys()) {
    if (!known.has(branch)) versions.push({ branch });
  }
  const rows = versions.map(php => {
    const current = installed.get(php.branch);
    const isDefault = php.branch === ov.php_default;
    const name = 'PHP ' + php.branch;
    const download = php.version ? `<button class="with-icon sm ${current ? 'ghost' : 'primary'}" data-act="task" data-task
      data-title="${tx(current ? 'update_named' : 'install_named', { name })}" data-args='${esc(JSON.stringify(['php', 'install', php.branch]))}'>
      ${actionIcon(current ? 'restart' : 'download')}${tx(current ? 'software_update' : 'install')}</button>` : '';
    return `<tr>
      <th scope="row">PHP ${esc(php.branch)}</th>
      <td>${esc(php.version ?? '—')}</td>
      <td><div class="status-tags">${current ? `<span class="badge ok">${esc(current)}</span>` : availability(false)}
        ${isDefault ? `<span class="badge">${tx('default')}</span>` : ''}</div></td>
      <td class="actions">${current ? `
        <button class="with-icon sm ghost" data-act="php-ext" data-branch="${esc(php.branch)}">${actionIcon('extensions')}${tx('extensions')}</button>
        ${isDefault ? '' : `<button class="with-icon sm" data-act="php-use" data-branch="${esc(php.branch)}">${actionIcon('check')}${tx('set_default')}</button>`}` : ''}
        ${download}${current ? uninstallButton('php', php.branch, name) : ''}</td>
    </tr>`;
  }).join('');
  const note = !remote ? tx('versions_loading')
    : remote.error ? `${tx('versions_failed')} · ${esc(remote.error)}. ${tx('install_from_file')} <code>apler-ds php install 8.3 --from path\\php.zip</code>` : '';
  $('#environment-content').innerHTML = `<section class="card environment-section php-versions">
    <div class="section-heading"><h3>PHP</h3><button class="with-icon ghost" data-act="php-reload">${actionIcon('restart')}${tx('reload_list')}</button></div>
    ${note ? `<p class="muted small">${note}</p>` : ''}
    ${rows ? `<div class="table-scroll environment-table"><table><thead><tr><th>${tx('version')}</th><th>${tx('latest_release')}</th><th>${tx('status')}</th><th><span class="sr-only">${tx('actions')}</span></th></tr></thead><tbody>${rows}</tbody></table></div>` : ''}
  </section>
  ${profilesCard()}`;
}

// ---------- databases ----------
async function loadDb() {
  try { state.db = await invoke('db_servers'); } catch (e) { state.db = { error: String(e) }; }
  if (state.tab === 'db') { renderDb(); autoLoadLists(); }
}

function autoLoadLists() {
  if (!state.db || state.db.error) return;
  for (const s of state.db.servers) {
    if (s.local && s.running && !state.dbLists[s.id]) loadDbList(s.id);
  }
}

async function loadDbList(id) {
  state.dbLists[id] = { loading: true };
  if (state.tab === 'db') renderDb();
  try { state.dbLists[id] = { rows: await invoke('db_databases', { id }) }; }
  catch (e) { state.dbLists[id] = { error: String(e) }; }
  if (state.tab === 'db') renderDb();
}

function adminerButton(server, database) {
  return '<button class="with-icon sm ghost" data-act="db-adminer" data-id="' + esc(server.id) + '"'
    + (database === undefined ? '' : ' data-database="' + esc(database) + '"')
    + ' title="' + tx('open_in_adminer') + '"' + (server.local && !server.running ? ' disabled' : '')
    + '>' + actionIcon('open') + 'Adminer</button>';
}

async function openAdminer(button, command, args) {
  button.disabled = true;
  try {
    const url = await invoke(command, { ...args, theme: preferences.theme, language: preferences.language });
    await invoke('open_url', { url });
  } catch (error) {
    const message = String(error);
    toast(['adminer_php_required', 'adminer_sqlite_missing', 'adminer_remote_tls'].includes(message) ? t(message) : message, true);
  } finally {
    button.disabled = false;
  }
}

function dbCard(s) {
  const list = state.dbLists[s.id];
  let body;
  if (!list) body = `<p class="muted small">${s.local && !s.running ? t('start_to_list') : t('list_not_loaded')}</p>`;
  else if (list.loading) body = `<p class="muted small">${tx('loading')}</p>`;
  else if (list.error) body = `<p class="muted small" style="color:var(--bad)">${esc(list.error)}</p>`;
  else body = `<div class="table-scroll"><table class="dbtable"><thead><tr><th>${tx('database')}</th><th style="text-align:right">${tx('size')}</th><th><span class="sr-only">${tx('actions')}</span></th></tr></thead><tbody>${
    list.rows.map((r) => `<tr class="${r.system ? 'sys' : ''}"><td>${esc(r.name)}${r.system ? ` <span class="badge">${tx('system_db')}</span>` : ''}</td><td class="size">${esc(Number.isFinite(r.size) ? formatDbSize(r.size) : r.size_text)}</td>
      <td class="actions">${adminerButton(s, r.name)}${r.system ? '' : `<button class="with-icon sm danger" data-act="db-drop" data-id="${esc(s.id)}" data-name="${esc(r.name)}">${actionIcon('delete')}${tx('delete')}</button>`}</td></tr>`).join('')
  }</tbody></table></div>`;
  const canUse = !s.local || s.running;
  const createRow = `<div class="row" style="margin-top:10px"><input id="newdb-${esc(s.id)}" aria-label="${tx('new_db_name')}" class="inline new-db-name" placeholder="my_database" pattern="[A-Za-z0-9_]+" autocomplete="off" ${canUse ? '' : 'disabled'}>
    <button class="with-icon sm" data-act="db-create" data-id="${esc(s.id)}" ${canUse ? '' : 'disabled'}>${actionIcon('add')}${tx('create_db')}</button></div>`;

  const status = s.local
    ? `<span class="dot ${!s.exe_ok ? 'bad' : s.running ? 'ok' : ''}"></span>${!s.exe_ok ? t('damaged') : s.running ? t('running') : t('stopped')}`
    : `<span class="badge">${tx('remote')}</span>`;
  const actions = s.local
    ? `<button class="with-icon sm" data-act="svc" data-name="${esc(s.id)}" data-do="${s.running ? 'stop' : 'start'}" ${s.exe_ok ? '' : 'disabled'}>${actionIcon(s.running ? 'stop' : 'play')}${s.running ? t('stop') : t('start')}</button>
       <button class="with-icon sm" data-act="db-pass" data-id="${esc(s.id)}" ${s.running ? '' : 'disabled'} title="${s.running ? '' : t('start_server_first')}">${actionIcon('key')}${tx('change_password')}</button>${uninstallButton('package', s.id, s.name)}`
    : `<button class="with-icon sm" data-act="db-check" data-id="${esc(s.id)}">${actionIcon('check')}${tx('check')}</button>
       <button class="with-icon sm" data-act="db-edit" data-id="${esc(s.id)}">${actionIcon('edit')}${tx('edit')}</button>
       <button class="with-icon sm danger" data-act="db-rm" data-id="${esc(s.id)}">${actionIcon('delete')}${tx('delete')}</button>`;
  const field = (key, val) => `<label>${tx(key)}<span class="pwrow"><input readonly value="${esc(val)}"><button class="sm ghost" data-act="copy-field" data-id="${esc(s.id)}" data-field="${key}" title="${tx('copy')}" aria-label="${tx('copy')}"><span class="ui-icon" aria-hidden="true">&#xE8C8;</span></button></span></label>`;
  return `<div class="card">
    <div class="db-head"><b>${esc(s.name)}</b><span class="badge">${esc(s.kind_label)}</span>${status}
      ${s.password === '' ? `<span class="badge warn">${tx('password_empty')}</span>` : ''}<span class="grow"></span>${actions}</div>
    <div class="kv">
      ${field('host', s.host)}${field('port', String(s.port))}${field('login', s.user)}
      <label>${tx('password')}<span class="pwrow"><input id="pw-${esc(s.id)}" type="password" readonly value="${esc(s.password)}" placeholder="(${tx('empty')})">
        <button class="sm ghost" data-act="pw-eye" data-id="${esc(s.id)}" title="${tx('toggle_password')}" aria-label="${tx('show_password')}" aria-pressed="false">${actionIcon('show')}</button>
        <button class="sm ghost" data-act="copy-field" data-id="${esc(s.id)}" data-field="password" title="${tx('copy')}" aria-label="${tx('copy')}"><span class="ui-icon" aria-hidden="true">&#xE8C8;</span></button></span></label>
    </div>
    <div class="row"><b class="small">${tx('databases')}${list && list.rows ? ' (' + list.rows.length + ')' : ''}</b>
      <button class="with-icon sm ghost" data-act="db-list" data-id="${esc(s.id)}" ${s.local && !s.running ? 'disabled' : ''}>${actionIcon(list && list.rows ? 'restart' : 'list')}${list && list.rows ? t('refresh') : t('show_databases')}</button>${adminerButton(s)}</div>
    ${body}
    ${createRow}
  </div>`;
}

function renderDb() {
  const d = state.db;
  const el = $('#tab-db');
  if (!d) { el.innerHTML = `<div class="head"><h2>${tx('databases')}</h2></div><p class="muted">${tx('loading')}</p>`; return; }
  if (d.error) { el.innerHTML = `<div class="head"><h2>${tx('databases')}</h2></div><p class="muted">${esc(d.error)}</p>`; return; }
  const inst = d.installable.map((i) => `<button class="with-icon" data-act="task" data-task data-title="${tx('install_named', { name: i.label })}" data-args='["pkg","install","${esc(i.package)}"]'>${actionIcon('download')}${tx('install_named', { name: i.label })}</button>`).join(' ');
  el.innerHTML = `<div class="head"><h2>${tx('databases')}</h2><button class="with-icon primary" data-act="dbr-open">${actionIcon('add')}${tx('add_remote')}</button></div>
    ${d.servers.length ? d.servers.map(dbCard).join('') : `<p class="empty">${tx('no_servers')}</p>`}
    ${inst ? `<div class="card"><h4>${tx('install_servers')}</h4><p class="muted small">${tx('servers_help')}</p><div class="row">${inst}</div></div>` : ''}`;
  setBusyUi(state.busy, state.taskTitle);
}

function randomPassword(n = 16) {
  const abc = 'abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  const a = new Uint32Array(n);
  crypto.getRandomValues(a);
  return Array.from(a, (x) => abc[x % abc.length]).join('');
}

function dbServer(id) { return state.db && state.db.servers.find((s) => s.id === id); }

function setPasswordVisibility(input, button, visible) {
  input.type = visible ? 'text' : 'password';
  button.setAttribute('aria-pressed', String(visible));
  button.innerHTML = actionIcon(visible ? 'hide' : 'show');
}

function openRemoteDialog(s) {
  $('#dbr-title').textContent = s ? t('edit_remote') : t('remote_sql');
  $('#dbr-id').value = s ? s.id : '';
  $('#dbr-name').value = s ? s.name : '';
  $('#dbr-kind').value = s ? s.kind : 'mysql';
  $('#dbr-host').value = s ? s.host : '';
  $('#dbr-port').value = s ? s.port : 3306;
  $('#dbr-user').value = s ? s.user : '';
  $('#dbr-pass').value = s ? s.password : '';
  $('#dbr-tls').checked = s ? Boolean(s.tls) : true;
  $('#dbr-ca').value = s?.tls?.ca_file ?? '';
  $('#dbr-ca-option').hidden = !$('#dbr-tls').checked;
  setPasswordVisibility($('#dbr-pass'), $('[data-act="dbr-eye"]'), false);
  $('#dbr-test').textContent = '';
  $('#dbremote').showModal();
}

function remoteForm() {
  return { kind: $('#dbr-kind').value, host: $('#dbr-host').value.trim(), port: Number($('#dbr-port').value), user: $('#dbr-user').value.trim(), password: $('#dbr-pass').value,
    tls: $('#dbr-tls').checked ? { ca_file: $('#dbr-ca').value.trim() || null } : null };
}
$('#dbr-tls').addEventListener('change', () => { $('#dbr-ca-option').hidden = !$('#dbr-tls').checked; });

// ---------- environment ----------
function environmentVisible(section) {
  return state.tab === 'environment' && state.environment === section;
}

async function loadPorts() {
  try { state.ports = await invoke('ports_get'); }
  catch (error) { state.ports = { error: String(error) }; }
  state.lan = await invoke('lan_access_get').catch(() => null);
  if (environmentVisible('services')) renderEnvironment();
}

async function loadRuntimeStatus() {
  try { state.runtimes = await invoke('runtime_status'); }
  catch (error) { state.runtimes = { error: String(error) }; }
  if (environmentVisible('runtimes') || environmentVisible('network')) renderEnvironment();
}

function selectEnvironment(section) {
  state.environment = section;
  $('#environment-nav').querySelectorAll('button').forEach(button => button.setAttribute('aria-pressed', String(button.dataset.section === section)));
  renderEnvironment();
  if (!state.ov) refresh();
  if (section === 'services') loadPorts();
  if (section === 'updates') loadEnvironmentUpdates();
  if (section === 'php') {
    if (!state.phpRemote) loadPhpRemote();
    if (!state.profiles) loadProfiles();
  }
  if (section === 'runtimes' || section === 'network') loadRuntimeStatus();
  if (section === 'network') loadHttps();
}

function availability(value, yes = 'available', no = 'not_installed') {
  return `<span class="badge ${value ? 'ok' : ''}">${tx(value ? yes : no)}</span>`;
}

function renderEnvironment() {
  const el = $('#environment-content');
  const focusedPort = document.activeElement?.dataset.port;
  if (!state.ov) {
    el.innerHTML = `<p class="empty">${tx('loading')}</p>`;
    return;
  }
  switch (state.environment) {
    case 'php': renderPhp(); break;
    case 'services': el.innerHTML = environmentServices(); break;
    case 'runtimes': el.innerHTML = environmentRuntimes(); break;
    case 'network': el.innerHTML = environmentNetwork(); break;
    case 'tools': el.innerHTML = environmentTools(); break;
    case 'updates': el.innerHTML = environmentUpdates(); break;
  }
  if (focusedPort) [...el.querySelectorAll('[data-port]')].find(input => input.dataset.port === focusedPort)?.focus({ preventScroll: true });
  setBusyUi(state.busy, state.taskTitle);
}

function environmentServices() {
  const services = state.ov.services;
  const active = services.filter(service => service.running).length;
  const serviceRows = services.map(service => `<div class="environment-service">
    <strong>${esc(service.label || service.name)}</strong>
    ${serviceState(service)}
    ${service.port ? `<span class="muted small">:${service.port}</span>` : ''}
  </div>`).join('');
  const data = state.ports;
  const rows = Array.isArray(data) ? data.map(port => {
    const value = state.portDraft.get(port.key) ?? port.current;
    return `<tr>
      <th scope="row">${esc(port.label)}</th>
      <td><input type="number" min="1" max="65535" class="inline port-input" data-port="${esc(port.key)}" aria-label="${tx('port')} · ${esc(port.label)}" value="${esc(value)}"></td>
      <td class="muted">${port.node ? tx('dev_port') : port.default}${!port.node && port.current !== port.default ? ` · ${tx('changed')}` : ''}</td>
      <td>${port.busy ? `<span class="service-state bad"><span class="dot" aria-hidden="true"></span>${tx('in_use')}</span><small class="port-owner muted">${tx(port.busy)}</small>`
        : port.managed ? `<span class="service-state ok"><span class="dot" aria-hidden="true"></span>${tx('port_managed')}</span>`
        : `<span class="service-state"><span class="dot" aria-hidden="true"></span>${tx('port_available')}</span>`}</td>
    </tr>`;
  }).join('') : '';
  return `<section class="card environment-section">
      <div class="section-heading"><div><h3>${tx('services')}</h3><p class="small muted">${tx('services_running')} ${tx('service_count', { active, total: services.length })}</p></div>
      <button class="with-icon ghost" data-act="services-tab">${actionIcon('open')}${tx('manage_services')}</button></div>
      ${serviceRows ? `<div class="environment-services">${serviceRows}</div>` : `<p class="small muted">${tx('no_services')}</p>`}
    </section>
    <section class="card environment-section">
      <div class="section-heading"><div><h3>${tx('service_ports')}</h3><p class="small muted">${tx('ports_help')}</p></div>
      <button class="with-icon ghost" data-act="ports-reload">${actionIcon('restart')}${tx('check_ports')}</button></div>
      ${rows ? `<div class="table-scroll environment-table"><table>
        <thead><tr><th>${tx('service')}</th><th>${tx('port')}</th><th>${tx('default')}</th><th>${tx('status')}</th></tr></thead><tbody>${rows}</tbody></table></div>
        <div class="row section-actions"><button class="with-icon primary" data-act="ports-apply" data-task>${actionIcon('check')}${tx('apply')}</button>
        <button class="with-icon ghost" data-act="ports-reset" data-task>${actionIcon('reset')}${tx('reset_defaults')}</button></div>`
        : `<p class="muted small">${data?.error ? esc(data.error) : tx('loading')}</p>`}
      ${typeof state.lan === 'boolean' ? `<div class="lan-access"><label class="check-row"><input type="checkbox" id="lan-access" aria-describedby="lan-access-help" ${state.lan ? 'checked' : ''}>${tx('lan_access')}</label>
        <p id="lan-access-help" class="muted small">${tx('lan_access_help')}</p></div>` : ''}
    </section>`;
}

function environmentRuntimes() {
  const runtime = state.runtimes;
  const value = (key) => runtime?.[key]
    ? `<code>${esc(runtime[key])}</code>`
    : runtime?.error ? '<span class="muted">—</span>' : runtime ? availability(false) : tx('loading');
  return `<div class="environment-grid">
    <section class="card environment-section">
      <div class="section-heading"><h3>Node.js</h3><button class="with-icon ghost" data-act="runtime-reload">${actionIcon('restart')}${tx('refresh')}</button></div>
      ${runtime?.error ? `<p class="muted small">${esc(runtime.error)}</p>` : ''}
      <dl class="environment-facts"><dt>Node.js (PATH)</dt><dd>${value('node')}</dd>
        <dt>npm</dt><dd>${value('npm')}</dd><dt>Node.js · Devstack</dt><dd>${value('managed_node')}</dd></dl>
      <div class="row">${(runtime?.node_versions ?? []).map(version =>
        `<span class="badge">${esc(version)}</span>${uninstallButton('node-version', version, 'Node.js ' + version)}`).join('')}</div>
      <div class="row"><button data-act="node-catalog">${tx('runtime_load_lts')}</button>
        <select id="node-catalog" class="inline" hidden aria-label="Node.js LTS"></select>
        <button id="node-catalog-install" class="primary" data-act="runtime-install" data-runtime="node" data-task hidden>${tx('install')}</button>
      </div>
      <div class="row section-actions"><button class="with-icon" data-act="open-url" data-url="https://nodejs.org/en/download">${actionIcon('open')}nodejs.org</button></div>
    </section>
    <section class="card environment-section">
      <div class="section-heading"><h3>Python</h3></div>
      <dl class="environment-facts"><dt>Python 3.13 · Devstack</dt><dd>${value('python')}</dd></dl>
      <div class="row">${(runtime?.python_versions ?? []).map(version =>
        `<span class="badge">${esc(version)}</span>${uninstallButton('python-version', version, 'Python ' + version)}`).join('')}</div>
      <div class="row"><input id="python-version" class="inline" placeholder="3.13" aria-label="Python version" value="3.13">
        <button class="primary" data-act="runtime-install" data-runtime="python" data-task>${tx('install')}</button>
      </div>
      ${runtime?.python ? (runtime.python_versions?.length ? '' : uninstallButton('tool', 'python', 'Python (DevStack)')) : `<div class="row section-actions"><button class="with-icon" data-act="task" data-task data-title="Python 3.13" data-args='["python-install"]'>${actionIcon('download')}${tx('install_named', { name: 'Python 3.13' })}</button></div>`}
    </section>
  </div>`;
}

function environmentNetwork() {
  const runtime = state.runtimes;
  const https = state.https;
  const ca = state.ov.https_ca;
  return `<div class="environment-grid">
    <section class="card environment-section">
      <div class="section-heading"><h3>HTTPS</h3></div>
      <dl class="environment-facts"><dt>${tx('local_ca')}</dt><dd>${availability(ca, 'created', 'not_created')}</dd>
        <dt>${tx('windows_trust')}</dt><dd>${https ? availability(https.trusted, 'yes', 'no') : '—'}</dd></dl>
      <div class="row section-actions"><button class="with-icon" data-act="task" data-task data-title="${tx('enable_https')}" data-args='["https","setup"]'>${actionIcon('lock')}${tx(ca ? 'renew_certificates' : 'enable_https')}</button></div>
      <p class="muted small section-note">${tx('https_help')}</p>
    </section>
    <section class="card environment-section">
      <div class="section-heading"><h3>hosts</h3>
        ${runtime?.hosts_synced == null ? '' : `<span class="badge ${runtime.hosts_synced ? 'ok' : 'warn'}">${tx(runtime.hosts_synced ? 'hosts_synced' : 'hosts_outdated')}</span>`}</div>
      ${runtime?.hosts_path ? `<p class="small muted path-text">${esc(runtime.hosts_path)}</p>` : ''}
      ${runtime?.domains?.length ? `<div class="status-tags host-domains">${runtime.domains.map(domain => `<span class="badge">${esc(domain)}</span>`).join('')}</div>` : ''}
      ${runtime?.error ? `<p class="muted small">${esc(runtime.error)}</p>` : ''}
      <div class="row section-actions"><button class="with-icon" data-act="task" data-task data-title="${tx('sync_hosts')}" data-args='["hosts","sync"]'>${actionIcon('restart')}${tx('sync_hosts')}</button></div>
    </section>
  </div>`;
}

function environmentTools() {
  const ov = state.ov;
  return `<div class="environment-grid">
    <section class="card environment-section">
      <div class="section-heading"><h3>${tx('tools_certs')}</h3></div>
      <dl class="environment-facts"><dt>Composer</dt><dd>${availability(ov.composer)} ${ov.composer ? uninstallButton('tool', 'composer', 'Composer') : ''}</dd>
        <dt>WP-CLI</dt><dd>${availability(ov.wpcli)} ${ov.wpcli ? uninstallButton('tool', 'wp-cli', 'WP-CLI') : ''}</dd><dt>cacert.pem</dt><dd>${availability(ov.cacert)} ${ov.cacert ? uninstallButton('tool', 'cacert', 'cacert.pem') : ''}</dd></dl>
      <div class="row section-actions"><button class="with-icon" data-act="task" data-task data-title="Composer, WP-CLI, cacert" data-args='["tools","install"]'>${actionIcon(ov.composer && ov.wpcli ? 'restart' : 'download')}${tx(ov.composer && ov.wpcli ? 'software_update' : 'download')}</button></div>
    </section>
    <section class="card environment-section">
      <div class="section-heading"><h3>${tx('cli_tools')}</h3></div>
      <dl class="environment-facts"><dt>${tx('bin_path')}</dt><dd>${availability(ov.in_path, 'yes', 'path_missing')}</dd></dl>
      <p class="muted small section-note">${tx('php_per_folder')}</p>
      <div class="row section-actions"><button class="with-icon" data-act="task" data-task data-title="${tx('path_add')}" data-args='["setup"]'>${actionIcon('add')}${tx('path_add')}</button></div>
    </section>
  </div>`;
}

let updatePackages;
let appUpdate = null;
let announcedUpdate = '';

async function loadAppUpdate() {
  appUpdate = await invoke('update_status').catch(() => null);
  const notice = await invoke('update_notice').catch(() => null);
  if (notice) toast(notice.error ? t('update_start_failed', { error: notice.error }) : t('update_done', { version: notice.version }), Boolean(notice.error));
  if (appUpdate?.phase === 'available' && announcedUpdate !== appUpdate.version) {
    announcedUpdate = appUpdate.version;
    if (!notice && !environmentVisible('updates')) toast(t('update_available', { version: appUpdate.version }));
  }
  renderAppUpdate();
}

function renderAppUpdate() {
  const card = $('#app-update');
  if (!card) return;
  const focused = card.contains(document.activeElement) ? document.activeElement.dataset.act : null;
  const notesOpen = card.querySelector('details')?.open;
  card.innerHTML = appUpdateCard();
  if (notesOpen && card.querySelector('details')) card.querySelector('details').open = true;
  if (focused) (card.querySelector(`[data-act="${focused}"]`) ?? card.querySelector('button:not(:disabled)'))?.focus({ preventScroll: true });
}

function appUpdateCard() {
  const { current = state.appVersion ?? '', installed, phase, version, notes, progress, error } = appUpdate ?? {};
  const button = (act, icon, label, attributes = '') => `<button class="with-icon ${act === 'update-install' ? 'primary' : 'ghost'}" data-act="${act}" ${attributes}>${actionIcon(icon)}${tx(label)}</button>`;
  const status = !appUpdate ? tx('loading')
    : !installed ? tx('update_not_installed')
    : phase === 'checking' ? tx('update_checking')
    : phase === 'downloading' ? tx('update_downloading', { version })
    : phase === 'installing' ? tx('update_installing')
    : version ? tx('update_available', { version })
    : phase === 'current' ? tx('update_current') : '';
  const action = !installed ? ''
    : phase === 'downloading' ? button('update-cancel', 'close', 'cancel')
    : phase === 'available' ? button('update-install', 'download', 'software_update', `data-task ${state.busy ? 'disabled' : ''}`)
    : button('update-check', 'restart', 'check_updates', phase === 'checking' || phase === 'installing' ? 'disabled' : '');
  return `<div class="section-heading"><div><h3>Apler Devstack ${esc(current)}</h3><p class="muted small" role="status">${status}</p></div>${action}</div>
    ${phase === 'downloading' ? `<progress max="100" ${progress == null ? '' : `value="${progress}"`} aria-label="${tx('update_downloading', { version })}"></progress>` : ''}
    ${error ? `<p class="err small" role="alert">${tx(error)}</p>` : ''}
    ${phase === 'available' ? `<p class="muted small">${tx(state.busy ? 'update_error_busy' : 'update_install_help')}</p>` : ''}
    ${version && notes ? `<details><summary>${tx('app_changes')}</summary><p class="update-notes">${esc(notes)}</p></details>` : ''}`;
}

async function loadEnvironmentUpdates() {
  const snapshot = {};
  updatePackages = snapshot;
  const load = async (key, command) => {
    try { snapshot[key] = { status: 'fulfilled', value: await invoke(command) }; }
    catch (reason) { snapshot[key] = { status: 'rejected', reason }; }
    if (updatePackages === snapshot && environmentVisible('updates')) renderEnvironment();
  };
  if (environmentVisible('updates')) renderEnvironment();
  await Promise.all([load('packages', 'package_updates'), load('php', 'php_remote'), load('adminer', 'update_adminer')]);
}

function newerVersion(target, current) {
  if (!/^\d+(\.\d+)*$/.test(target || '') || !/^\d+(\.\d+)*$/.test(current || '')) return false;
  const left = target.split('.').map(Number);
  const right = current.split('.').map(Number);
  for (let i = 0; i < Math.max(left.length, right.length); i++) {
    const diff = (left[i] ?? 0) - (right[i] ?? 0);
    if (diff) return diff> 0;
  }
  return false;
}

function environmentUpdates() {
  const snapshot = updatePackages;
  const task = (label, args) => `<button class="with-icon sm" data-act="task" data-task
    data-title="${esc(label)}" data-args='${esc(JSON.stringify(args))}'>${actionIcon('download')}${tx('software_update')}</button>`;
  const row = (name, installed, available, detail) => `<tr><th scope="row">${esc(name)}</th><td>${installed ? esc(installed) : '—'}</td>
    <td>${available ? esc(available) : '—'}</td><td>${detail}</td></tr>`;
  const table = rows => `<div class="table-scroll environment-table"><table><thead><tr><th>${tx('version')}</th><th>${tx('installed')}</th>
    <th>${tx('update_target')}</th><th>${tx('status')}</th></tr></thead><tbody>${rows}</tbody></table></div>`;
  const result = (entry, render) => !entry ? `<p class="muted small">${tx('loading')}</p>`
    : entry.status === 'rejected' ? `<p class="muted small">${esc(entry.reason)}</p>` : render(entry.value);

  const adminer = snapshot?.adminer;
  const adminerRow = () => {
    if (!adminer) return row('Adminer', null, null, tx('loading'));
    if (adminer.status === 'rejected') return row('Adminer', null, null, esc(adminer.reason));
    const { installed, catalog, updated, error } = adminer.value;
    const detail = error ? esc(error) : !catalog ? tx('adminer_unavailable')
      : updated ? tx('adminer_updated') : tx('update_no_newer_package');
    return row('Adminer', installed, catalog, detail);
  };
  return `<section class="card environment-section" id="app-update">${appUpdateCard()}</section>
  <section class="card environment-section">
    <div class="section-heading"><div><h3>${tx('environment_updates')}</h3><p class="muted small">${tx('update_catalog_help')}</p></div>
    <button class="with-icon ghost" data-act="updates-check" ${snapshot?.packages && snapshot?.php && adminer ? '' : 'disabled'}>${actionIcon('restart')}${tx('check_updates')}</button></div>
    <p class="muted small">${tx('adminer_auto')}</p>
    ${result(snapshot?.packages, packages => table(packages.map(pkg => {
      // The installed Apache build is not recorded, so offer the current one without comparing versions.
      if (pkg.installed && pkg.name === 'apache') {
        const running = state.ov.services.some(service => service.name === 'apache' && service.running);
        return row(pkg.label, pkg.installed, pkg.catalog, running ? tx('update_stop_apache') : task('Apache', ['apache', 'install']));
      }
      const detail = !pkg.installed ? 'not_installed'
        : !pkg.catalog ? 'update_external_package'
        : newerVersion(pkg.catalog, pkg.installed) ? 'update_manual_package' : 'update_no_newer_package';
      return row(pkg.label, pkg.installed, pkg.catalog, tx(detail));
    }).join('') + adminerRow()))}
  </section>
  <section class="card environment-section">
    <div class="section-heading"><h3>PHP</h3></div>
    ${result(snapshot?.php, releases => {
      const apacheRunning = state.ov.services.some(service => service.name === 'apache' && service.running);
      const current = new Map(releases.map(release => [release.branch, release.version]));
      return state.ov.php_installed.length ? table(state.ov.php_installed.map(php => {
        const latest = current.get(php.branch);
        const detail = !latest ? tx('update_external_package')
          : !newerVersion(latest, php.version) ? tx('update_no_newer_package')
          : apacheRunning ? tx('update_stop_apache')
          : task('PHP ' + php.branch, ['php', 'install', php.branch]);
        return row('PHP ' + php.branch, php.version, latest, detail);
      }).join('')) : `<p class="muted small">${tx('not_installed')}</p>`;
    })}
  </section>
  <section class="card environment-section">
    <div class="section-heading"><h3>${tx('tools')}</h3></div>
    <div class="environment-service"><strong>Composer · WP-CLI · cacert.pem</strong>${task('Composer, WP-CLI, cacert', ['tools', 'install'])}</div>
    <p class="small muted section-note">${tx('update_runtime_help')}</p>
    <p class="small muted section-note">${tx('update_project_help')}</p>
  </section>`;
}

// ---------- application settings ----------
async function loadDesktop() {
  try {
    [state.desktop, state.appVersion] = await Promise.all([invoke('settings_get'), invoke('app_version')]);
  }
  catch (error) { state.desktop = { error: String(error) }; }
  renderSettings();
}

function desktopForm() {
  return {
    projects_dir: $('#projects-dir').value.trim(),
    terminal: $('#ui-terminal').value,
    terminal_path: $('#terminal-path').value.trim() || null,
    discovery_dirs: $('#discovery-dirs').value.split('\n').map(path => path.trim()).filter(Boolean),
    ide: $('#ui-ide').value,
    ide_path: $('#ide-path').value.trim() || null,
    autostart: $('#app-autostart').checked,
    start_in_tray: $('#app-start-tray').checked,
    update_check: $('#app-update-check').checked,
  };
}

function renderSettings(draft = state.desktop) {
  const themeOptions = themes.map(theme => `<option value="${theme}" ${preferences.theme === theme ? 'selected' : ''}>${tx(theme)}</option>`).join('');
  const languageOptions = Object.entries(languages).map(([code, label]) =>
    `<option value="${code}" lang="${code}" ${preferences.language === code ? 'selected' : ''}>${esc(label)}</option>`
  ).join('');
  const terminals = {
    cmd: 'CMD', windows_terminal: 'Windows Terminal', powershell: 'PowerShell', warp: 'Warp', custom: t('terminal_custom'),
  };
  const terminalOptions = Object.entries(terminals).map(([id, label]) =>
    `<option value="${id}" ${draft?.terminal === id ? 'selected' : ''}>${esc(label)}</option>`
  ).join('');
  const ideOptions = Object.entries({ vscode: 'VS Code', phpstorm: 'PhpStorm', rustrover: 'RustRover', custom: t('terminal_custom') })
    .map(([id, label]) => `<option value="${id}" ${draft?.ide === id ? 'selected' : ''}>${esc(label)}</option>`).join('');
  $('#tab-settings').innerHTML = `<div class="head"><h2>${tx('settings')}</h2></div>
    <section class="card settings-section">
      <div class="section-heading"><h3>${tx('appearance')}</h3></div>
      <div class="preferences-grid">
        <label>${tx('theme')}<select id="ui-theme">${themeOptions}</select></label>
        <label>${tx('language')}<select id="ui-language">${languageOptions}</select></label>
      </div>
    </section>
    <section class="card settings-section">
      <div class="section-heading"><h3>${tx('workspace')}</h3></div>
      ${!draft || draft.error ? `<p class="muted small">${draft?.error ? esc(draft.error) : tx('loading')}</p>` : `
        <div class="settings-fields">
          <label>${tx('projects_folder')}<input id="projects-dir" value="${esc(draft.projects_dir)}" aria-describedby="projects-help"></label>
          <p id="projects-help" class="muted small">${tx('projects_help')}</p>
          <label>${tx('discovery_dirs')}<textarea id="discovery-dirs" rows="3" aria-describedby="discovery-help">${esc((draft.discovery_dirs ?? []).join('\n'))}</textarea></label>
          <p id="discovery-help" class="muted small">${tx('discovery_help')}</p>
          <label class="row"><input type="checkbox" id="app-autostart" ${draft.autostart ? 'checked' : ''}>${tx('app_autostart')}</label>
          <label class="row"><input type="checkbox" id="app-start-tray" ${draft.start_in_tray ? 'checked' : ''}>${tx('app_start_tray')}</label>
          <label class="row"><input type="checkbox" id="app-update-check" ${draft.update_check ? 'checked' : ''}>${tx('update_auto')}</label>
          <label>${tx('ide_label')}<select id="ui-ide">${ideOptions}</select></label>
          <div id="ide-custom" ${draft.ide === 'custom' ? '' : 'hidden'}>
            <label for="ide-path">${tx('ide_exe')}</label>
            <div class="terminal-file">
              <input id="ide-path" value="${esc(draft.ide_path)}">
              <button class="with-icon" data-act="ide-browse">${actionIcon('folder')}${tx('browse')}</button>
            </div>
          </div>
          <label>${tx('terminal_app')}<select id="ui-terminal" aria-describedby="terminal-help">${terminalOptions}</select></label>
          <p id="terminal-help" class="muted small">${tx('terminal_help')}</p>
          <div id="terminal-custom" ${draft.terminal === 'custom' ? '' : 'hidden'}>
            <label for="terminal-path">${tx('terminal_exe')}</label>
            <div class="terminal-file">
              <input id="terminal-path" value="${esc(draft.terminal_path)}">
              <button class="with-icon" data-act="terminal-browse">${actionIcon('folder')}${tx('browse')}</button>
            </div>
          </div>
        </div>
        <div class="row section-actions"><button class="with-icon primary" data-act="save-desktop">${actionIcon('save')}${tx('save')}</button></div>`}
    </section>
    <section class="card settings-section">
      <div class="section-heading"><h3>${tx('diagnostics')}</h3></div>
      <p class="muted small">${tx('diagnostics_help')}</p>
      <label class="row"><input type="checkbox" id="diagnostics-enabled" ${diagnosticsEnabled() ? 'checked' : ''}>${tx('diagnostics_enable')}</label>
      <div class="row section-actions" ${diagnosticsEnabled() ? '' : 'hidden'} id="diagnostics-open"><button class="with-icon" data-act="about-diagnostics">${actionIcon('report')}${tx('diagnostics_open')}</button></div>
    </section>
    <section class="card settings-section">
      <div class="section-heading"><h3>${tx('about_app')}</h3></div>
      <p>Apler DevStack ${esc(state.appVersion ?? '')}</p>
      <details><summary>${tx('app_changes')}</summary>
        <p class="muted">${tx('app_changes_summary')}</p>
      </details>
      <div class="row">
        <button class="with-icon" data-act="open-url" data-url="https://aleks-r.com/">${actionIcon('open')}aleks-r.com</button>
        <button class="with-icon" data-act="about-licenses">${actionIcon('info')}${tx('app_licenses')}</button>
      </div>
    </section>`;
}

function changeLanguage(locale) {
  const draft = $('#projects-dir') ? desktopForm() : state.desktop;
  setPreference('language', locale);
  translateStaticUi();
  renderSettings(draft);
  if (state.ov) renderFoot();
  $('#ui-language').focus();
}

function showResult(title, text) {
  $('#result-title').textContent = title;
  $('#result-text').textContent = text;
  $('#result').showModal();
}

// ---------- log ----------
let recentLog = [];

function renderLogTail() {
  const tail = $('#tail');
  renderConsole(tail, recentLog.join('\n') || t('activity_log_empty'));
  tail.scrollTop = tail.scrollHeight;
}

function consoleLine(line) {
  const span = document.createElement('span');
  if (/(?:\berror\b|\bfailed\b|fatal)/iu.test(line)) span.className = 'console-error';
  span.textContent = line;
  return span;
}

function renderConsole(output, text) {
  const lines = text.split('\n');
  const fragment = document.createDocumentFragment();
  for (const [index, line] of lines.entries()) {
    if (index) fragment.append('\n');
    fragment.append(consoleLine(line));
  }
  output.replaceChildren(fragment);
}

function appendLog(line) {
  recentLog = [...recentLog.slice(-7), line];
  renderLogTail();
  const log = $('#log');
  const atEnd = log.scrollTop + log.clientHeight>= log.scrollHeight - 30;
  log.append(consoleLine(line), '\n');
  if (atEnd) log.scrollTop = log.scrollHeight;
}

// ---------- context actions ----------
async function copyText(text) {
  try { await navigator.clipboard.writeText(text); return true; }
  catch {
    const field = document.createElement('textarea');
    field.value = text;
    field.style.cssText = 'position:fixed;left:-9999px';
    const focus = document.activeElement;
    (document.querySelector('dialog[open]') ?? document.body).append(field);
    field.select();
    try { return document.execCommand('copy'); } catch { return false; }
    finally { field.remove(); focus?.focus(); }
  }
}

async function collectDebug() {
  $('#debug-status').textContent = t('report_generating');
  try {
    const r = await invoke('debug_report');
    state.debugText = r.text; state.debugDir = r.dir;
    renderConsole($('#debug-text'), r.text);
    const ok = await copyText(r.text);
    $('#debug-status').textContent = (ok ? t('clipboard_ok') : t('copy_manually')) + ' ' + t('file') + ': ' + r.file;
    if (ok) toast(t('clipboard_ok'));
  } catch (e) {
    $('#debug-status').textContent = `${t('error')}: ` + e;
    toast(String(e), true);
  }
}

// ---------- event handlers ----------
const contextMenu = $('#context-menu');
const contextActions = new WeakMap();

function closeContextMenu() {
  if (contextMenu.matches(':popover-open')) contextMenu.hidePopover();
}

document.addEventListener('contextmenu', (event) => {
  closeContextMenu();

  const row = event.target.closest('#tab-services .service-row, #tab-sites .site-row');
  if (!row) {
    // Keep the system menu where there is text to paste or copy.
    if (!event.target.closest('input, textarea, pre') && !String(getSelection())) event.preventDefault();
    return;
  }
  event.preventDefault();

  const more = $('.site-more', row);
  const sourceButtons = [...row.querySelectorAll('.service-actions> button[data-act], .site-actions button[data-act]')]
    .filter(button => button !== more && !(more?.disabled && button.closest('.site-menu')));
  if (!sourceButtons.length) return;

  const buttons = sourceButtons.map(source => {
    const button = source.cloneNode(true);
    button.removeAttribute('data-act');
    button.removeAttribute('data-task');
    button.classList.remove('primary', 'soft', 'site-icon-action');
    if (source.classList.contains('site-icon-action')) {
      const label = document.createElement('span');
      label.textContent = source.getAttribute('aria-label');
      button.append(label);
    }
    button.classList.add('ghost');
    contextActions.set(button, source);
    return button;
  });
  contextMenu.replaceChildren(...buttons);
  contextMenu.showPopover();

  const bounds = event.target.getBoundingClientRect();
  const x = event.button === 2 ? event.clientX : bounds.left;
  const y = event.button === 2 ? event.clientY : bounds.bottom;
  contextMenu.style.left = Math.max(8, Math.min(x, innerWidth - contextMenu.offsetWidth - 8)) + 'px';
  contextMenu.style.top = Math.max(8, Math.min(y, innerHeight - contextMenu.offsetHeight - 8)) + 'px';
  buttons.find(button => !button.disabled)?.focus({ preventScroll: true });
});

contextMenu.addEventListener('click', (event) => {
  const source = contextActions.get(event.target.closest('button'));
  if (!source) return;
  closeContextMenu();
  if (source.isConnected) source.click();
});
window.addEventListener('resize', closeContextMenu);

// ---------- backend events ----------
const glowHover = matchMedia('(hover: hover) and (pointer: fine) and (prefers-reduced-motion: no-preference)');
document.addEventListener('pointermove', (e) => {
  if (!glowHover.matches || e.pointerType === 'touch') return;
  // Update every glowing element under the pointer: a button and the card around it.
  for (let target = e.target.closest?.('button, .site-card, .card'); target; target = target.parentElement?.closest('button, .site-card, .card')) {
    const bounds = target.getBoundingClientRect();
    target.style.setProperty('--glow-x', `${e.clientX - bounds.left}px`);
    target.style.setProperty('--glow-y', `${e.clientY - bounds.top}px`);
  }
}, { passive: true });

document.addEventListener('click', async (e) => {
  const nav = e.target.closest('#nav button');
  if (nav) { showTab(nav.dataset.tab); return; }
  const b = e.target.closest('[data-act]');
  if (!b || b.tagName === 'SELECT') return;
  if (b.tagName === 'A') e.preventDefault();
  const menu = b.closest('.site-menu');
  if (menu?.matches(':popover-open')) {
    menu.hidePopover();
    document.querySelector('[aria-controls="' + menu.id + '"]')?.focus();
  }
  const act = b.dataset.act;
  const serviceAction = act === 'svc' || act === 'site-start' || act === 'all';
  if (serviceAction) {
    if (state.busy || state.serviceBusy) return;
    state.serviceBusy = true;
    setBusyUi(state.busy, state.taskTitle);
  }
  try {
    switch (act) {
      case 'svc': {
        toast(t('working'));
        await showServiceOutcome('service_action', { name: b.dataset.name, action: b.dataset.do });
        if (state.tab === 'db') { delete state.dbLists[b.dataset.name]; await loadDb(); }
        await refresh();
        if ($('#site-processes').open) {
          const site = state.ov?.sites.find(site => site.name === $('#site-processes').dataset.site);
          if (site) renderProjectProcesses(site);
        }
        break;
      }
      case 'all': {
        await runBulk(b.dataset.do);
        await refresh();
        break;
      }
      case 'svc-log': {
        openLogViewer(b.dataset.name, false);
        break;
      }
      case 'uninstall': {
        const { kind, name, label } = b.dataset;
        if (kind === 'php') {
          const sites = state.ov.sites.filter(site => !site.proxy && site.php === name);
          if (sites.length) {
            toast(t('php_in_use', { name: label, sites: sites.map(site => site.name).join(', ') }), true);
            break;
          }
        }
        if (kind === 'package') {
          const sites = state.ov.sites.filter(site => site.database_server === name || site.services?.includes(name));
          if (sites.length) {
            toast(t('php_in_use', { name: label, sites: sites.map(site => site.name).join(', ') }), true);
            break;
          }
        }
        if (confirm(t('confirm_uninstall', { name: label }))) {
          await call('run_task', { title: t('delete') + ' · ' + label, args: ['uninstall', kind, name] });
        }
        break;
      }
      case 'quick-install': await installQuickStart(); break;
      case 'quick-close': closeQuickStart(); break;
      case 'quick-open': state.quick = { opened: true }; renderSites(); break;
      case 'task': {
        const args = JSON.parse(b.dataset.args);
        const [component, action, version] = args;
        const sites = action === 'install' && component === 'php'
          ? (state.ov?.sites ?? []).filter(site => site.php === version)
          : action === 'install' && (component === 'pkg' || component === 'apache')
            ? (state.ov?.sites ?? []).filter(site => component === 'apache' || site.database_server === version || site.services?.includes(version))
            : [];
        if (sites.length && !confirm(t('confirm_update_dependencies', { sites: sites.map(site => site.name).join(', ') }))) break;
        await call('run_task', { title: b.dataset.title, args });
        break;
      }
      case 'open-url': await call('open_url', { url: b.dataset.url }); rememberSite(b.dataset.site); break;
      case 'open-path': await call('open_path', { path: b.dataset.path }); break;
      case 'site-terminal': await call('site_open_terminal', { name: b.dataset.name }); break;
      case 'site-open-admin':
        b.disabled = true;
        try { await call('site_open_admin', { name: b.dataset.name }); }
        finally { b.disabled = false; }
        break;
      case 'site-details': await showSiteDetails(b.dataset.name); break;
      case 'site-details-close': $('#site-details').close(); break;
      case 'site-login-eye': await toggleSitePassword(b); break;
      case 'site-login-edit':
        $('#site-login-form').hidden = false;
        $('#site-login-username').focus();
        break;
      case 'site-login-cancel':
        $('#site-login-form').reset();
        $('#site-login-form').hidden = true;
        $('[data-act="site-login-edit"]')?.focus();
        break;
      case 'attach-open': openProjectAttachment(); break;
      case 'site-discover':
        b.disabled = true;
        try { await discoverProjects(); }
        finally { b.disabled = false; }
        break;
      case 'site-ide': await call('site_open_ide', { name: b.dataset.name }); break;
      case 'wordpress-login':
        b.disabled = true;
        try { await call('site_open_admin', { name: b.dataset.name, username: $('#wordpress-account').value }); }
        finally { b.disabled = false; }
        break;
      case 'site-db-env': {
        const text = await call('site_database_env', { name: b.dataset.name, withPassword: b.hasAttribute('data-password') });
        toast(t(await copyText(text) ? 'copied' : 'copy_failed'));
        break;
      }
      case 'site-export': {
        const data = await call('site_export', { name: b.dataset.name });
        const url = URL.createObjectURL(new Blob([data], { type: 'application/json' }));
        const link = document.createElement('a');
        link.download = b.dataset.name + '.devstack.json';
        link.href = url;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        break;
      }
      case 'site-db-backup': {
        b.disabled = true;
        try {
          const path = await call('site_database_backup', { name: b.dataset.name });
          toast(path);
          if ($('#site-details').open && currentSiteDetails?.name === b.dataset.name) await showSiteDetails(b.dataset.name);
        } finally { b.disabled = false; }
        break;
      }
      case 'site-start': {
        try { await call('site_start', { name: b.dataset.name }); toast(t('done')); }
        finally { await refresh(); }
        break;
      }
      case 'site-pin': {
        const pinned = new Set(siteListPrefs.pinned ?? []);
        if (!pinned.delete(b.dataset.name)) pinned.add(b.dataset.name);
        siteListPrefs.pinned = [...pinned];
        saveSiteList();
        renderSites();
        break;
      }
      case 'tail-open': showTab('log'); break;
      case 'site-view':
        siteListPrefs.view = b.dataset.view === 'cards' ? 'cards' : 'list';
        siteListPrefs.compact = b.dataset.view === 'compact';
        saveSiteList();
        renderSites();
        break;
      case 'site-jobs': openProjectProcesses(b.dataset.name); break;
      case 'site-jobs-close': $('#site-processes').close(); break;
      case 'site-log': openLogViewer(b.dataset.name, true); break;
      case 'log-close': $('#log-viewer').close(); break;
      case 'site-jobs-example': {
        const field = $('#site-jobs-config');
        const jobs = [['queue', 'php artisan queue:work'], ['scheduler', 'php artisan schedule:work']];
        const add = jobs.filter(([key]) => !field.value.split('\n').some(line => line.trim().startsWith(key + '=')));
        field.value = [field.value.trim(), ...add.map(([key, command]) => key + '=' + command)].filter(Boolean).join('\n');
        field.focus();
        break;
      }
      case 'attach-close': $('#attach-project').close(); break;
      case 'attach-detect': await detectProjectAttachment(); break;
      case 'attach-pick': {
        const path = await call('project_folder_pick', { current: $('#attach-path').value.trim() || state.ov?.projects_dir });
        if (path && $('#attach-project').open) {
          $('#attach-path').value = path;
          await detectProjectAttachment();
        }
        break;
      }
      case 'ns-open': await openNewSite(b.dataset.template); break;
      case 'ns-cancel': $('#newsite').close(); break;
      case 'pw-eye': {
        const inp = document.getElementById('pw-' + b.dataset.id);
        if (inp) setPasswordVisibility(inp, b, inp.type === 'password');
        break;
      }
      case 'copy-field': {
        const srv = dbServer(b.dataset.id);
        if (!srv) break;
        const map = { host: srv.host, port: String(srv.port), login: srv.user, password: srv.password };
        toast((await copyText(map[b.dataset.field] ?? '')) ? t('copied') : t('copy_failed'));
        break;
      }
      case 'php-ext': await openExtDialog(b.dataset.branch); break;
      case 'pe-save': await saveExtCheckboxes(); break;
      case 'pe-close': $('#phpext').close(); break;
      case 'pecl-install': {
        const name = b.dataset.extension ?? $('#pe-name').value.trim().toLowerCase();
        if (!/^[a-z0-9_]+$/.test(name)) { toast(t('extension_name_error'), true); break; }
        await checkExtensionBuild(name, $('#pe-name').dataset.branch);
        break;
      }
      case 'pecl-alternative':
        await installExtension(b.dataset.extension, b.dataset.branch);
        break;
      case 'pp-new': openProfileDialog(null, true); break;
      case 'pp-edit': openProfileDialog(state.profiles.profiles.find((p) => p.name === b.dataset.name), false); break;
      case 'pp-dup': openProfileDialog(state.profiles.profiles.find((p) => p.name === b.dataset.name), true); break;
      case 'pp-cancel': $('#phpprofile').close(); break;
      case 'pp-del': {
        const msg = t('confirm_delete_profile', { name: b.dataset.name });
        if (confirm(msg)) { await call('php_profile_delete', { name: b.dataset.name }); toast(t('apache_restarted')); await loadProfiles(); }
        break;
      }
      case 'db-adminer':
        await openAdminer(b, 'db_adminer', { id: b.dataset.id, database: b.dataset.database ?? null });
        break;
      case 'site-adminer':
        await openAdminer(b, 'site_adminer', { name: b.dataset.name });
        break;
      case 'db-list': await loadDbList(b.dataset.id); break;
      case 'db-create': {
        const inp = document.getElementById('newdb-' + b.dataset.id);
        const name = (inp && inp.value || '').trim();
        if (!/^[A-Za-z0-9_]{1,63}$/.test(name)) { toast(t('db_name_error'), true); break; }
        b.disabled = true;
        await call('db_create', { id: b.dataset.id, name });
        toast(t('db_created', { name }));
        await loadDbList(b.dataset.id);
        break;
      }
      case 'db-drop': {
        const srv = dbServer(b.dataset.id);
        if (confirm(t('confirm_delete_db', { name: b.dataset.name, server: srv?.name ?? '' }))) {
          b.disabled = true;
          await call('db_drop', { id: b.dataset.id, name: b.dataset.name });
          toast(t('db_deleted', { name: b.dataset.name }));
          await loadDbList(b.dataset.id);
        }
        break;
      }
      case 'db-check': {
        const srv = dbServer(b.dataset.id);
        b.disabled = true;
        toast(await call('db_test', { kind: srv.kind, host: srv.host, port: srv.port, user: srv.user, password: srv.password, tls: srv.tls }));
        break;
      }
      case 'db-edit': openRemoteDialog(dbServer(b.dataset.id)); break;
      case 'db-rm':
        if (confirm(t('confirm_remove_remote'))) {
          await call('db_remote_remove', { id: b.dataset.id });
          delete state.dbLists[b.dataset.id];
          await loadDb();
        }
        break;
      case 'dbr-open': openRemoteDialog(null); break;
      case 'dbr-cancel': $('#dbremote').close(); break;
      case 'dbr-eye': {
        const input = $('#dbr-pass');
        setPasswordVisibility(input, b, input.type === 'password');
        break;
      }
      case 'dbr-test': {
        $('#dbr-test').textContent = t('checking');
        try { $('#dbr-test').textContent = await invoke('db_test', remoteForm()); }
        catch (err) { $('#dbr-test').textContent = String(err); }
        break;
      }
      case 'db-pass': {
        const srv = dbServer(b.dataset.id);
        $('#dbp-id').value = srv.id;
        $('#dbp-title').textContent = `${t('new_password')}: ` + srv.name;
        $('#dbp-pass').value = randomPassword();
        $('#dbp-note').textContent = srv.local ? t('password_help') : '';
        $('#dbpass').showModal();
        break;
      }
      case 'dbp-gen': $('#dbp-pass').value = randomPassword(); break;
      case 'dbp-cancel': $('#dbpass').close(); break;
      case 'site-more': toggleSiteMenu(b); break;
      case 'site-open-log': state.taskFailed = ''; showTab('log'); break;
      case 'task-bar-close': state.taskFailed = ''; renderTaskBar(); break;
      case 'site-rebuild':
        await call('site_build_frontend', { name: b.dataset.name, title: t('retry_build') + ': ' + b.dataset.name });
        break;
      case 'site-check': {
        b.disabled = true;
        const txt = await call('site_check', { name: b.dataset.name });
        showResult(t('site_check', { name: b.dataset.name }), txt);
        break;
      }
      case 'result-close': $('#result').close(); break;
      case 'result-copy': toast((await copyText($('#result-text').textContent)) ? t('copied') : t('copy_failed')); break;
      case 'site-rm':
        if (confirm(t('confirm_remove_site', { name: b.dataset.name }))) {
          toast(await call('site_remove', { name: b.dataset.name }));
          await refresh();
        }
        break;
      case 'env-section': selectEnvironment(b.dataset.section); break;
      case 'services-tab': showTab('services'); break;
      case 'runtime-reload': await loadRuntimeStatus(); break;
      case 'node-catalog': {
        b.disabled = true;
        try {
          const versions = await call('node_catalog');
          const select = $('#node-catalog');
          if (!select) break;
          select.replaceChildren(...versions.map(version => new Option(version, version)));
          select.hidden = !versions.length;
          $('#node-catalog-install').hidden = !versions.length;
        } finally { b.disabled = false; }
        break;
      }
      case 'runtime-install': {
        const runtime = b.dataset.runtime;
        const version = $(runtime === 'node' ? '#node-catalog' : '#python-version').value.trim();
        if (!/^\d+(?:\.\d+){1,2}$/.test(version)) { toast(t('runtime_bad_version'), true); break; }
        await call('run_task', {
          title: t('install_named', { name: (runtime === 'node' ? 'Node.js ' : 'Python ') + version }),
          args: ['runtime-install', runtime, version],
        });
        break;
      }
      case 'ports-apply': {
        const changes = {};
        for (const input of document.querySelectorAll('input[data-port]')) {
          const value = Number(input.value);
          if (!Number.isInteger(value) || value < 1 || value> 65535) { toast(t('port_error'), true); return; }
          changes[input.dataset.port] = value;
        }
        b.disabled = true;
        toast(t('applying_ports'));
        toast(await call('ports_set', { changes }));
        state.portDraft.clear();
        await loadPorts(); await refresh(); break;
      }
      case 'ports-reset':
        if (confirm(t('confirm_reset_ports'))) {
          toast(await call('ports_reset'));
          state.portDraft.clear();
          await loadPorts(); await refresh();
        }
        break;
      case 'ports-reload':
        b.disabled = true;
        await refresh();
        await loadPorts();
        break;
      case 'save-desktop': {
        const settings = desktopForm();
        await call('settings_set', { settings });
        state.desktop = settings;
        toast(t('saved'));
        await refresh(); break;
      }
      case 'about-diagnostics': showTab('debug'); break;
      case 'bulk-toggle': {
        setBulk(b.dataset.name, b.checked);
        break;
      }
      case 'about-licenses': showResult(t('app_licenses'), await call('app_licenses')); break;
      case 'ide-browse':
      case 'terminal-browse': {
        const ide = act === 'ide-browse';
        const input = $(ide ? '#ide-path' : '#terminal-path');
        b.disabled = true;
        try {
          const selection = await call('terminal_pick', { current: input.value.trim() || null, filter: t(ide ? 'ide_exe' : 'terminal_exe') + ' (*.exe)' });
          if (selection) input.value = selection;
        } finally { b.disabled = false; }
        break;
      }
      case 'php-use': await call('php_use', { branch: b.dataset.branch }); await loadPhpRemote(); await refresh(); break;
      case 'update-check': await call('update_check'); break;
      case 'update-install': await call('update_install'); break;
      case 'update-cancel': await call('update_cancel'); break;
      case 'updates-check': await loadEnvironmentUpdates(); break;
      case 'php-reload': state.phpRemote = null; renderPhp(); await loadPhpRemote(); break;
      case 'clear-log':
        await call('clear_log');
        $('#log').textContent = '';
        recentLog = [];
        renderLogTail();
        break;
      case 'debug-collect': await collectDebug(); break;
      case 'debug-copy': if (state.debugText) toast((await copyText(state.debugText)) ? t('copied') : t('copy_failed'), false); break;
      case 'debug-folder': if (state.debugDir) await call('open_path', { path: state.debugDir }); break;
    }
  } catch (_) { /* The error was already shown */ }
  finally {
    if (serviceAction) {
      state.serviceBusy = false;
      setBusyUi(state.busy, state.taskTitle);
    }
    if (b.tagName === 'BUTTON' && (act === 'ports-apply' || act === 'site-check' || act === 'db-check' || act === 'db-create' || act === 'db-drop')) b.disabled = false;
  }
});

document.addEventListener('input', event => {
  if (event.target.id === 'site-search' && state.ov) renderSites();
  if (event.target.matches('input[data-port]')) state.portDraft.set(event.target.dataset.port, event.target.value);
});

document.addEventListener('change', async (e) => {
  if (e.target.matches('[data-quick-choice]')) {
    state.quick = { ...state.quick, choice: { ...state.quick?.choice, [e.target.dataset.quickChoice]: e.target.value } };
    renderQuickStart();
    return;
  }
  if (e.target.matches('[data-quick]')) {
    const skip = new Set(state.quick?.skip ?? quickOptional);
    if (e.target.checked) skip.delete(e.target.dataset.quick);
    else skip.add(e.target.dataset.quick);
    state.quick = { ...state.quick, skip };
    renderQuickStart();
    return;
  }
  if (e.target.id === 'diagnostics-enabled') {
    try { localStorage.setItem('devstack.diagnostics', e.target.checked ? 'on' : 'off'); } catch {}
    $('#diagnostics-open').hidden = !e.target.checked;
    applyDiagnostics();
  }
  if (e.target.id === 'lan-access') {
    const input = e.target;
    input.disabled = true;
    try {
      await call('lan_access_set', { enabled: input.checked });
      state.lan = input.checked;
      toast(t('saved'));
    } catch (_) { input.checked = state.lan; }
    finally { input.disabled = false; }
    return;
  }
  if (e.target.id === 'site-sort' || e.target.id === 'site-grouping') {
    siteListPrefs[e.target.id === 'site-sort' ? 'sort' : 'grouping'] = e.target.value;
    saveSiteList();
    if (state.ov) renderSites();
  }
  if (e.target.id === 'ui-ide') $('#ide-custom').hidden = e.target.value !== 'custom';
  if (e.target.id === 'site-filter' && state.ov) renderSites();
  if (e.target.id === 'ui-terminal') $('#terminal-custom').hidden = e.target.value !== 'custom';
  if (e.target.id === 'pe-profile') renderExtCheckboxes();
  if (e.target.id === 'ui-theme' && themes.includes(e.target.value)) {
    setPreference('theme', e.target.value);
    return;
  }
  if (e.target.id === 'ui-language' && Object.hasOwn(languages, e.target.value)) {
    changeLanguage(e.target.value);
    return;
  }
  const sel = e.target.closest('select[data-act="site-php"]');
  if (sel) {
    try {
      await call('site_set_php', { name: sel.dataset.name, branch: sel.value });
      toast(`${sel.dataset.name}: PHP ${sel.value}. ${t('apache_restarted')}`);
    } catch (_) { await refresh(); }
  }
  const prof = e.target.closest('select[data-act="site-profile"]');
  if (prof) {
    try {
      await call('site_set_profile', { name: prof.dataset.name, profile: prof.value });
      toast(`${prof.dataset.name}: ${t('php_profile')} ${prof.value}. ${t('apache_restarted')}`);
      await loadProfiles();
    } catch (_) { await loadProfiles(); }
  }
  if (e.target.name === 'ns-mode' || e.target.name === 'ns-language') updateNsCatalog();
  if (e.target.id === 'ns-template') updateNsHints();
  if (e.target.id === 'ns-version') updateSitePhpHint(true);
  if (e.target.id === 'ns-admin-create') updateNsAdmin();
  if (e.target.id === 'ns-php' || e.target.name === 'laravel-stack') updateSitePhpHint();
});
document.addEventListener('input', (e) => { if (e.target.id === 'ns-name') updateNsPath(); });

$('#newsite').addEventListener('close', () => { $('#ns-admin-password').value = ''; });

$('#newsite-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  newSiteError();
  const name = $('#ns-name').value.trim();
  if (state.ov.sites.some(site => site.name === name)) {
    newSiteError(t('site_exists', { name }));
    $('#ns-name').focus();
    return;
  }
  const template = $('#ns-template').value;
  const stack = $('[name="laravel-stack"]:checked').value;
  let vars = $('#ns-vars').value.split('\n').map((line) => line.trim()).filter(Boolean);
  if (template === 'laravel') {
    if ($('#db-prepare').open || !await prepareDatabase($('#ns-laravel-db').value)) return;
    vars = [
      `stack=${stack}`,
      `database=${$('#ns-laravel-db').value}`,
      `build_frontend=${stack !== 'blade' || $('#ns-laravel-build').checked}`,
    ];
  } else if (template === 'nextjs') {
    vars = [
      `language=${$('#ns-next-language').value}`,
      `router=${$('#ns-next-router').value}`,
      `tailwind=${$('#ns-next-tailwind').checked ? 'tailwind' : 'no-tailwind'}`,
    ];
  }
  if (templateVersions[template]) {
    vars = vars.filter((value) => value.split('=')[0].trim() !== 'version');
    vars.push('version=' + $('#ns-version').value);
  }
  if (blankTemplates.has(template) || fixedSetupTemplates.has(template)) vars = [];
  const php = $('#ns-php').disabled ? null : $('#ns-php').value;
  const admin = $('#ns-admin-password').disabled ? null : {
    username: $('#ns-admin-username').value.trim(),
    email: $('#ns-admin-email').value.trim(),
    password: $('#ns-admin-password').value,
  };
  const submit = $('#newsite-form button[type=submit]');
  submit.disabled = true;
  newSiteRunning = true;
  try {
    await invoke('site_new', { name, template, php, vars, admin, keep: $('#ns-keep').checked, profile: $('#ns-profile').disabled ? null : $('#ns-profile').value });
    $('#newsite').close();
  } catch (err) {
    newSiteRunning = false;
    newSiteError(t(String(err)));
  } finally { submit.disabled = false; }
});

$('#phpprofile-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const name = $('#pp-name').value.trim();
  const existing = $('#pp-existing').value;
  if (!existing && state.profiles.profiles.some((p) => p.name === name)) { toast(t('profile_exists'), true); return; }
  const extensions = [...document.querySelectorAll('#pp-exts input:checked')].map((i) => i.value);
  try {
    await invoke('php_profile_save', { name, label: $('#pp-label').value.trim(), extensions, iniText: $('#pp-ini').value });
    $('#phpprofile').close();
    toast(t('profile_saved') + ' ' + t('apache_restarted'));
    await loadProfiles();
  } catch (err) { toast(String(err), true); }
});

$('#dbr-kind').addEventListener('change', () => {
  const cur = Number($('#dbr-port').value);
  if (cur === 3306 || cur === 5432) $('#dbr-port').value = $('#dbr-kind').value === 'postgres' ? 5432 : 3306;
});

$('#dbremote-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  try {
    await invoke('db_remote_save', { id: $('#dbr-id').value, name: $('#dbr-name').value.trim(), ...remoteForm() });
    $('#dbremote').close();
    state.dbLists = {};
    await loadDb();
    toast(t('server_saved'));
  } catch (err) { toast(String(err), true); }
});

$('#dbpass-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const id = $('#dbp-id').value;
  try {
    await invoke('db_set_password', { id, password: $('#dbp-pass').value });
    $('#dbpass').close();
    toast(t('password_changed'));
    await loadDb();
  } catch (err) { toast(String(err), true); }
});

// ---------- startup ----------
listen('task-start', ({ payload }) => {
  state.siteProgress = payload.site;
  state.taskFailed = '';
  if (payload.site?.name === state.lastReadySite) state.lastReadySite = null;
  setBusyUi(true, payload.title);
  if (payload.site && state.tab === 'sites') renderSites();
});
listen('site-phase', ({ payload }) => {
  state.siteProgress = payload;
  if (state.tab === 'sites') renderSites();
});
listen('setup-step', ({ payload }) => {
  if (!state.quick?.running) return;
  state.quick.steps[payload.name] = payload.step;
  renderQuickStart();
});
listen('task-log', (ev) => appendLog(ev.payload));
listen('task-done', async (ev) => {
  const { ok, title, site } = ev.payload;
  state.siteProgress = null;
  const quick = state.quick?.running;
  if (quick) {
    state.quick.running = false;
    // The task can end before it reaches every component.
    if (ok) try { localStorage.setItem('devstack.quick-start', 'off'); } catch {}
    for (const [name, step] of Object.entries(state.quick.steps)) if (step !== 'done' && step !== 'permission') state.quick.steps[name] = 'failed';
  }
  // The quick start card already shows the result.
  const silent = quick && state.tab === 'sites';
  state.taskFailed = ok || silent ? '' : title;
  newSiteDraft = newSiteRunning && !ok;
  newSiteRunning = false;
  setBusyUi(false);
  if (ok && site) state.lastReadySite = site.name;
  if (!silent) toast(`${title}: ${ok ? t('done') : t('task_failed')}`, !ok);
  state.phpRemote = null;
  state.dbLists = {};
  await refresh();
  if (state.tab === 'environment') selectEnvironment(state.environment);
  if (state.profiles || environmentVisible('php')) await loadProfiles();
  if (state.tab === 'db') loadDb();
});

async function openTrayTab() {
  const tab = await invoke('tray_take_tab').catch(() => null);
  if (tab === 'sites' || tab === 'log') showTab(tab);
  if (tab === 'php') { showTab('environment'); selectEnvironment('php'); }
  if (tab === 'update') { showTab('environment'); selectEnvironment('updates'); }
  if (tab === 'new-site') {
    showTab('sites');
    if (!state.ov) await refresh();
    if (state.ov) $('#tab-sites [data-act="ns-open"]:not([data-template])').click();
  }
}

listen('tray:navigate', openTrayTab);
listen('update:changed', loadAppUpdate);
listen('tray:services-changed', () => refresh());

$('#local-tool-buttons').innerHTML = Object.entries(localTools)
  .map(([template, label]) => `<button type="button" class="with-icon" data-act="ns-open" data-template="${template}" data-task>${actionIcon('add')}${label}</button>`).join('');
translateStaticUi();
applyDiagnostics();
openTrayTab();
loadAppUpdate();

(async () => {
  const lines = await invoke('get_log').catch(() => []);
  renderConsole($('#log'), lines.join('\n') + (lines.length ? '\n' : ''));
  recentLog = lines.slice(-8);
  renderLogTail();
  if (state.tab === 'sites') loadProfiles();
  await refresh();
  if (state.ov && state.ov.busy && !state.busy) {
    state.siteProgress = state.ov.site_progress;
    setBusyUi(true, t('task_running'));
    if (state.tab === 'sites') renderSites();
  }
  // Refresh service status while the main WebView is open.
  setInterval(() => {
    if ((state.tab === 'services' || state.tab === 'sites') && !document.hidden && !state.busy && !state.serviceBusy && !contextMenu.matches(':popover-open')) refresh(true);
  }, 3000);
})();
