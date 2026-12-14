// SchemaHouse viewer: pan, zoom, fit, theme, search, details and deep links.
// Plain script, no dependencies. Text is only ever written with textContent.
(function () {
  'use strict';

  var data = JSON.parse(document.getElementById('sh-data').textContent);
  var root = document.documentElement;
  var canvas = document.getElementById('canvas');
  var svg = canvas.querySelector('svg');
  var details = document.getElementById('details');
  var search = document.getElementById('search');
  var results = document.getElementById('results');

  var byName = new Map();
  var byId = new Map();
  var entries = [];
  data.tables.forEach(function (t) {
    byName.set(t.name, t);
    if (t.id) byId.set(t.id, t);
    entries.push({ key: t.name.toLowerCase(), table: t, column: null });
    t.columns.forEach(function (c) {
      entries.push({ key: c.name.toLowerCase(), table: t, column: c.name });
    });
  });

  function el(tag, text, cls) {
    var e = document.createElement(tag);
    if (text !== undefined && text !== null) e.textContent = String(text);
    if (cls) e.className = cls;
    return e;
  }

  // ---- Theme (follows the system until toggled) ----
  var media = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
  var themeChosen = false;
  function setTheme(dark) {
    root.setAttribute('data-theme', dark ? 'dark' : 'light');
  }
  setTheme(media !== null && media.matches);
  if (media && media.addEventListener) {
    media.addEventListener('change', function (e) {
      if (!themeChosen) setTheme(e.matches);
    });
  }
  document.getElementById('theme').addEventListener('click', function () {
    themeChosen = true;
    setTheme(root.getAttribute('data-theme') !== 'dark');
  });

  // ---- View: viewBox = (vx, vy, width / s, height / s), s = pixels per unit ----
  var home = (svg.getAttribute('viewBox') || '0 0 1 1').split(/\s+/).map(Number);
  var vx = home[0], vy = home[1], s = 1, minS = 0.05, maxS = 4;

  // The canvas size and position, read from layout only on fit, resize and
  // when the canvas itself changes size (not on every wheel or pointer move).
  var box = { w: 1, h: 1, left: 0, top: 0 };
  function measure() {
    var r = canvas.getBoundingClientRect();
    box = {
      w: Math.max(canvas.clientWidth, 1),
      h: Math.max(canvas.clientHeight, 1),
      left: r.left,
      top: r.top
    };
  }
  function size() {
    return box;
  }
  // vx, vy and s change at once; the viewBox is written once per frame.
  var pending = false;
  function apply() {
    if (pending) return;
    pending = true;
    requestAnimationFrame(function () {
      pending = false;
      svg.setAttribute('viewBox', vx + ' ' + vy + ' ' + box.w / s + ' ' + box.h / s);
    });
  }
  function fitScale() {
    var z = size();
    return Math.min(z.w / home[2], z.h / home[3]);
  }
  function fit() {
    measure();
    var z = size(), f = fitScale();
    minS = f / 2;
    maxS = Math.max(4, f * 2);
    s = f;
    vx = home[0] + home[2] / 2 - z.w / (2 * s);
    vy = home[1] + home[3] / 2 - z.h / (2 * s);
    apply();
  }
  // Zooms by `factor` keeping the canvas point (px, py) fixed.
  function zoomAt(px, py, factor) {
    var next = Math.min(maxS, Math.max(minS, s * factor));
    vx += px / s - px / next;
    vy += py / s - py / next;
    s = next;
    apply();
  }
  function zoomCenter(factor) {
    var z = size();
    zoomAt(z.w / 2, z.h / 2, factor);
  }
  function centerOn(rect) {
    var z = size();
    s = Math.min(maxS, Math.max(s, Math.min(1, maxS)));
    vx = rect[0] + rect[2] / 2 - z.w / (2 * s);
    vy = rect[1] + rect[3] / 2 - z.h / (2 * s);
    apply();
  }
  function local(e) {
    return { x: e.clientX - box.left, y: e.clientY - box.top };
  }

  document.getElementById('fit').addEventListener('click', fit);
  document.getElementById('zoom-in').addEventListener('click', function () { zoomCenter(1.25); });
  document.getElementById('zoom-out').addEventListener('click', function () { zoomCenter(0.8); });
  // The canvas changed size (the details panel opened or closed, the window
  // resized): keep the view's centre, taken from the size before, and
  // rewrite the viewBox so the scale stays s. A callback that finds the size
  // unchanged (the observer's first one, right after fit()) does nothing.
  function resized() {
    var w = Math.max(canvas.clientWidth, 1), h = Math.max(canvas.clientHeight, 1);
    if (w === box.w && h === box.h) {
      measure();
      return;
    }
    var cx = vx + box.w / (2 * s), cy = vy + box.h / (2 * s);
    measure();
    minS = Math.min(minS, fitScale() / 2);
    vx = cx - box.w / (2 * s);
    vy = cy - box.h / (2 * s);
    apply();
  }
  if (typeof ResizeObserver !== 'undefined') {
    new ResizeObserver(resized).observe(canvas);
  } else {
    window.addEventListener('resize', resized);
  }

  canvas.addEventListener('wheel', function (e) {
    e.preventDefault();
    var unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? size().h : 1;
    var p = local(e);
    zoomAt(p.x, p.y, Math.exp(-e.deltaY * unit * 0.0015));
  }, { passive: false });

  // Drag pans, a click on a table selects it, two pointers pinch-zoom.
  var pointers = new Map();
  var press = null;
  var pinch = null;
  function pinchState() {
    var p = Array.from(pointers.values());
    return {
      d: Math.hypot(p[0].x - p[1].x, p[0].y - p[1].y) || 1,
      x: (p[0].x + p[1].x) / 2,
      y: (p[0].y + p[1].y) / 2
    };
  }
  canvas.addEventListener('pointerdown', function (e) {
    if (e.pointerType === 'mouse' && e.button !== 0) return;
    canvas.setPointerCapture(e.pointerId);
    pointers.set(e.pointerId, local(e));
    if (pointers.size === 1) {
      press = { start: local(e), target: e.target, moved: false };
    } else if (pointers.size === 2) {
      if (press) press.moved = true;
      pinch = pinchState();
    }
  });
  canvas.addEventListener('pointermove', function (e) {
    var last = pointers.get(e.pointerId);
    if (!last) return;
    var p = local(e);
    pointers.set(e.pointerId, p);
    if (pointers.size >= 2 && pinch) {
      var next = pinchState();
      vx -= (next.x - pinch.x) / s;
      vy -= (next.y - pinch.y) / s;
      zoomAt(next.x, next.y, next.d / pinch.d);
      pinch = next;
      return;
    }
    if (press && !press.moved && Math.hypot(p.x - press.start.x, p.y - press.start.y) > 4) {
      press.moved = true;
      canvas.classList.add('panning');
    }
    if (press && press.moved) {
      vx -= (p.x - last.x) / s;
      vy -= (p.y - last.y) / s;
      apply();
    }
  });
  function release(e) {
    if (!pointers.delete(e.pointerId)) return;
    if (pointers.size < 2) pinch = null;
    if (pointers.size > 0) return;
    canvas.classList.remove('panning');
    if (press && !press.moved && e.type === 'pointerup' && press.target.closest) {
      var group = press.target.closest('g.table, g.view');
      var t = group && byId.get(group.getAttribute('id'));
      if (t) select(t, false);
    }
    press = null;
  }
  canvas.addEventListener('pointerup', release);
  canvas.addEventListener('pointercancel', release);

  // ---- Selection, details panel and deep links ----
  var selected = null;

  function mark(t, on) {
    var g = t && t.id ? document.getElementById(t.id) : null;
    if (g) g.classList.toggle('selected', on);
  }
  function setHash(t) {
    try {
      var path = location.pathname + location.search;
      history.replaceState(null, '', t ? '#t=' + encodeURIComponent(t.name) : path);
    } catch (err) {
      // Some file:// contexts refuse history changes; the selection still works.
    }
  }
  function select(t, center) {
    mark(selected, false);
    selected = t;
    mark(t, true);
    if (center && t.rect) centerOn(t.rect);
    showDetails(t);
    setHash(t);
  }
  function clearSelection() {
    mark(selected, false);
    selected = null;
    details.hidden = true;
    while (details.firstChild) details.removeChild(details.firstChild);
    setHash(null);
  }
  function fromHash() {
    var h = location.hash;
    if (h.indexOf('#t=') !== 0) return;
    var name;
    try {
      name = decodeURIComponent(h.slice(3));
    } catch (err) {
      return;
    }
    var t = byName.get(name);
    if (t) select(t, true);
  }
  window.addEventListener('hashchange', fromHash);

  function section(title) {
    details.appendChild(el('h3', title));
  }
  function para(text, cls) {
    if (text) details.appendChild(el('p', text, cls));
  }
  function tableLink(name) {
    var target = byName.get(name);
    var b = el('button', name);
    b.type = 'button';
    if (target) {
      b.addEventListener('click', function () { select(target, true); });
    } else {
      b.disabled = true;
    }
    return b;
  }
  function list(items, render) {
    var ul = el('ul');
    items.forEach(function (item) {
      var li = el('li');
      render(li, item);
      ul.appendChild(li);
    });
    details.appendChild(ul);
  }
  function names(cols) {
    return '(' + cols.join(', ') + ')';
  }
  function fkText(fk) {
    var text = ' ' + names(fk.columns) + ' \u2192 ' + names(fk.ref_columns);
    if (fk.on_delete) text += ' ON DELETE ' + fk.on_delete;
    if (fk.on_update) text += ' ON UPDATE ' + fk.on_update;
    if (fk.name) text += ' [' + fk.name + ']';
    return text;
  }

  function showDetails(t) {
    while (details.firstChild) details.removeChild(details.firstChild);
    var head = el('div', null, 'head');
    head.appendChild(el('h2', t.name));
    var close = el('button', '\u00d7');
    close.type = 'button';
    close.title = 'Close';
    close.addEventListener('click', clearSelection);
    head.appendChild(close);
    details.appendChild(head);
    details.appendChild(el('div', t.kind, 'kind'));
    para(t.comment, 'comment');
    if (t.note) {
      section('Note');
      para(t.note);
    }

    section('Columns');
    var table = el('table');
    t.columns.forEach(function (c) {
      var row = el('tr');
      var name = el('td');
      if (c.pk) name.appendChild(el('span', 'PK', 'badge'));
      if (c.fk) name.appendChild(el('span', 'FK', 'badge'));
      name.appendChild(document.createTextNode(c.name));
      if (c.comment) name.appendChild(el('div', c.comment, 'comment'));
      var type = el('td', null, 'type');
      type.appendChild(document.createTextNode(c.type + (c.nullable ? '' : ' NOT NULL')));
      if (c.default !== null) type.appendChild(el('div', 'default ' + c.default));
      if (c.generated !== null) type.appendChild(el('div', 'generated ' + c.generated));
      row.appendChild(name);
      row.appendChild(type);
      table.appendChild(row);
    });
    details.appendChild(table);

    if (t.indexes.length) {
      section('Indexes');
      list(t.indexes, function (li, i) {
        var text = (i.unique ? 'UNIQUE ' : '') + i.name + ' ' + names(i.columns);
        if (i.method) text += ' USING ' + i.method;
        if (i.predicate) text += ' WHERE ' + i.predicate;
        li.textContent = text;
      });
    }
    if (t.uniques.length) {
      section('Unique constraints');
      list(t.uniques, function (li, u) {
        li.textContent = (u.name ? u.name + ' ' : '') + names(u.columns);
      });
    }
    if (t.checks.length) {
      section('Check constraints');
      list(t.checks, function (li, c) {
        li.textContent = (c.name ? c.name + ': ' : '') + c.expression;
      });
    }
    if (t.outgoing.length) {
      section('References');
      list(t.outgoing, function (li, fk) {
        li.appendChild(tableLink(fk.table));
        li.appendChild(document.createTextNode(fkText(fk)));
      });
    }
    if (t.incoming.length) {
      section('Referenced by');
      list(t.incoming, function (li, fk) {
        li.appendChild(tableLink(fk.table));
        li.appendChild(document.createTextNode(fkText(fk)));
      });
    }
    if (t.definition) {
      section('Definition');
      details.appendChild(el('pre', t.definition));
    }
    details.hidden = false;
    details.scrollTop = 0;
  }

  // ---- Search ----
  var shown = [];
  var active = -1;
  var shownQuery = null;
  function hideResults() {
    results.hidden = true;
    shown = [];
    active = -1;
    shownQuery = null;
  }
  function highlight(i) {
    var items = results.children;
    if (active >= 0 && items[active]) items[active].classList.remove('active');
    active = i;
    if (active >= 0 && items[active]) {
      items[active].classList.add('active');
      items[active].scrollIntoView({ block: 'nearest' });
    }
  }
  function choose(hit) {
    hideResults();
    select(hit.table, true);
  }
  function runSearch() {
    var q = search.value.trim().toLowerCase();
    if (q && q === shownQuery) return;
    while (results.firstChild) results.removeChild(results.firstChild);
    if (!q) {
      hideResults();
      return;
    }
    shown = [];
    for (var i = 0; i < entries.length && shown.length < 50; i++) {
      if (entries[i].key.indexOf(q) !== -1) shown.push(entries[i]);
    }
    shownQuery = q;
    active = -1;
    if (!shown.length) {
      results.appendChild(el('li', 'No tables or columns match', 'none'));
    }
    shown.forEach(function (hit) {
      var li = el('li', hit.column === null ? hit.table.name : hit.column);
      li.setAttribute('role', 'option');
      if (hit.column !== null) li.appendChild(el('span', hit.table.name, 'sub'));
      results.appendChild(li);
    });
    results.hidden = false;
  }
  // The hit whose item contains `node`, if any.
  function hitAt(node) {
    for (; node && node !== results; node = node.parentNode) {
      if (node.parentNode === results) {
        return shown[Array.prototype.indexOf.call(results.children, node)];
      }
    }
    return undefined;
  }
  results.addEventListener('mousedown', function (e) {
    if (hitAt(e.target)) e.preventDefault();
  });
  results.addEventListener('click', function (e) {
    var hit = hitAt(e.target);
    if (hit) choose(hit);
  });
  search.addEventListener('input', runSearch);
  search.addEventListener('focus', function () { if (search.value.trim()) runSearch(); });
  search.addEventListener('keydown', function (e) {
    if (e.key === 'ArrowDown' && shown.length) {
      e.preventDefault();
      highlight((active + 1) % shown.length);
    } else if (e.key === 'ArrowUp' && shown.length) {
      e.preventDefault();
      highlight(active <= 0 ? shown.length - 1 : active - 1);
    } else if (e.key === 'Enter' && shown.length) {
      e.preventDefault();
      choose(shown[active >= 0 ? active : 0]);
    }
  });
  document.addEventListener('pointerdown', function (e) {
    if (!search.parentNode.contains(e.target)) hideResults();
  });
  document.addEventListener('keydown', function (e) {
    if (e.key === 'Escape') {
      if (search.value) {
        search.value = '';
        hideResults();
      } else if (!results.hidden) {
        hideResults();
      } else if (selected) {
        clearSelection();
      }
    } else if (e.key === '/' && document.activeElement !== search) {
      e.preventDefault();
      search.focus();
    }
  });

  fit();
  fromHash();
})();
