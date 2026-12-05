// Veclia mobile - interfejs. Logika sieciowa (Noise, TOFU, SOCKS5) jest w Rust (src-tauri).
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const state = { rooms: [], members: [], avatars: {}, me: "", connected: false };

function show(name) {
  for (const s of ["connect", "auth", "chat"]) $("s-" + s).classList.toggle("hidden", s !== name);
  $("btn-menu").classList.toggle("hidden", name !== "chat");
  $("drawer").classList.add("hidden");
}
const status = (id, t) => ($("status-" + id).textContent = t);

// ---------- pamiec ustawien (bez hasla)
const store = {
  get: (k, d = "") => { try { return localStorage.getItem("veclia." + k) ?? d; } catch { return d; } },
  set: (k, v) => { try { localStorage.setItem("veclia." + k, v); } catch {} },
};
$("addr").value = store.get("addr");
$("login").value = store.get("login");
$("display").value = store.get("display");
$("use-tor").checked = store.get("tor") === "1";
$("proxy").value = store.get("proxy", "127.0.0.1:9050");
syncTor();

function syncTor() {
  const onion = $("addr").value.includes(".onion");
  if (onion) $("use-tor").checked = true;
  $("tor-box").classList.toggle("hidden", !$("use-tor").checked);
}
$("addr").addEventListener("input", syncTor);
$("use-tor").addEventListener("change", syncTor);

// ---------- awatary
function avatarEl(login, display, cls = "") {
  const d = document.createElement("div");
  d.className = "avatar " + cls;
  const src = state.avatars[login];
  if (src) {
    const i = document.createElement("img");
    i.src = src;
    d.appendChild(i);
  } else {
    d.textContent = (display || login || "?").charAt(0).toUpperCase();
  }
  return d;
}

// ---------- widok czatu
function addMsg(login, display, text) {
  const box = $("msgs");
  const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
  const el = document.createElement("div");
  if (login) {
    el.className = "msg";
    const body = document.createElement("div");
    const who = document.createElement("div");
    who.className = "who";
    who.textContent = display || login;
    const txt = document.createElement("div");
    txt.className = "txt";
    txt.textContent = text;
    body.append(who, txt);
    el.append(avatarEl(login, display), body);
  } else {
    el.className = "sys";
    el.textContent = "* " + text;
  }
  box.appendChild(el);
  if (atBottom) box.scrollTop = box.scrollHeight;
}

function renderMembers() {
  const box = $("members");
  box.replaceChildren();
  for (const m of state.members) {
    const row = document.createElement("div");
    row.className = "member" + (m.online ? "" : " off");
    const name = document.createElement("span");
    name.textContent = (m.online ? "● " : "○ ") + m.display;
    row.append(avatarEl(m.login, m.display, "small"), name);
    box.appendChild(row);
  }
  const me = $("me-avatar");
  me.replaceChildren(...avatarEl(state.me, state.me, "big").childNodes);
  $("me-name").textContent = state.me;
}

function renderRooms() {
  const box = $("rooms");
  box.replaceChildren();
  for (const r of state.rooms) {
    const b = document.createElement("button");
    b.textContent = `#${r.id} · ${modeLabel(r.join_mode)}`;
    b.onclick = () => { $("room").value = r.id; checkInvite(); };
    box.appendChild(b);
  }
  checkInvite();
}
const modeLabel = (m) => ({ open: "otwarty", approval: "za zgodą", invite: "kod zaproszenia", closed: "zamknięty" }[m] || m);

function checkInvite() {
  const id = $("room").value.trim().toLowerCase();
  const need = state.rooms.some((r) => r.id === id && r.join_mode === "invite");
  $("invite-label").innerHTML = need
    ? '<span style="color:var(--warn)">Ten pokój wymaga KODU ZAPROSZENIA przy zakładaniu konta:</span>'
    : 'Kod zaproszenia <span class="dim">(tylko jeśli pokój go wymaga)</span>';
}
$("room").addEventListener("input", checkInvite);

// ---------- zdarzenia z serwera
function onServer(ev) {
  switch (ev.t) {
    case "hello":
      state.rooms = ev.rooms;
      renderRooms();
      status("auth", `Serwer „${ev.server}”. Wybierz pokój, zaloguj się lub załóż konto.`);
      break;
    case "auth_ok":
      state.me = ev.login;
      state.members = ev.members;
      $("msgs").replaceChildren();
      for (const h of ev.history) addMsg(h.from, h.display, h.text);
      addMsg(null, "", `zalogowano w #${ev.room}`);
      renderMembers();
      show("chat");
      store.set("login", $("login").value.trim());
      store.set("display", $("display").value.trim());
      break;
    case "auth_err":
      status("auth", "Odmowa: " + ev.reason);
      break;
    case "pending":
      status("auth", ev.reason + ".\nPo zatwierdzeniu dotknij ZALOGUJ.");
      break;
    case "chat":
      addMsg(ev.from, ev.display, ev.text);
      break;
    case "system":
      addMsg(null, "", ev.text);
      break;
    case "members":
      state.members = ev.members;
      renderMembers();
      break;
    case "avatar":
      state.avatars[ev.login] = "data:image/png;base64," + ev.png_b64;
      renderMembers();
      break;
    case "kicked":
      backToConnect("Rozłączono: " + ev.reason);
      break;
    case "closed":
      if (state.connected) backToConnect("Połączenie zamknięte.");
      break;
  }
}
listen("veclia", (e) => onServer(e.payload));

function backToConnect(msg) {
  state.connected = false;
  state.members = [];
  state.avatars = {};
  show("connect");
  status("connect", msg);
}

// ---------- akcje
$("btn-connect").onclick = async () => {
  const addr = $("addr").value.trim();
  if (!addr) return status("connect", "Podaj adres serwera.");
  const tor = $("use-tor").checked;
  store.set("addr", addr);
  store.set("tor", tor ? "1" : "0");
  store.set("proxy", $("proxy").value.trim());
  $("btn-connect").disabled = true;
  status("connect", "Łączenie…" + (tor ? " (przez Tor — może potrwać)" : ""));
  try {
    const info = await invoke("connect", { target: addr, proxy: tor ? $("proxy").value.trim() : null });
    state.connected = true;
    $("fp").textContent =
      "Połączono (szyfrowane). Odcisk serwera: " + info.fingerprint +
      (info.first_contact ? "\nPIERWSZY KONTAKT — porównaj odcisk z panelem zarządcy!" : "");
    status("auth", "");
    show("auth");
  } catch (e) {
    status("connect", "Błąd: " + e);
  } finally {
    $("btn-connect").disabled = false;
  }
};
$("addr").addEventListener("keydown", (e) => e.key === "Enter" && $("btn-connect").click());

function auth(register) {
  status("auth", "Wysyłam dane…");
  const login = $("login").value.trim();
  invoke("send", {
    msg: {
      t: "auth", room: $("room").value.trim(), login, password: $("password").value,
      register, display: $("display").value.trim() || login, invite: $("invite").value.trim(),
    },
  }).catch((e) => status("auth", "Błąd: " + e));
}
$("btn-login").onclick = () => auth(false);
$("btn-register").onclick = () => auth(true);
$("password").addEventListener("keydown", (e) => e.key === "Enter" && auth(false));
$("btn-back").onclick = async () => { await invoke("disconnect"); backToConnect(""); };
$("btn-leave").onclick = $("btn-back").onclick;

$("composer").addEventListener("submit", (e) => {
  e.preventDefault();
  const text = $("draft").value.trim();
  if (!text) return;
  $("draft").value = "";
  invoke("send", { msg: { t: "chat", text } }).catch((err) => addMsg(null, "", "Błąd: " + err));
});

$("btn-menu").onclick = () => $("drawer").classList.toggle("hidden");
$("btn-avatar").onclick = () => $("avatar-file").click();
$("avatar-file").addEventListener("change", async (e) => {
  const file = e.target.files[0];
  e.target.value = "";
  if (!file) return;
  try {
    const bmp = await createImageBitmap(file);
    const c = document.createElement("canvas");
    c.width = c.height = 64;
    const s = Math.min(bmp.width, bmp.height);
    c.getContext("2d").drawImage(bmp, (bmp.width - s) / 2, (bmp.height - s) / 2, s, s, 0, 0, 64, 64);
    const b64 = c.toDataURL("image/png").split(",")[1];
    if (b64.length * 0.75 > 24 * 1024) throw new Error("obraz po zmniejszeniu nadal za duży");
    await invoke("send", { msg: { t: "set_avatar", png_b64: b64 } });
  } catch (err) {
    addMsg(null, "", "Awatar: " + err);
  }
});
