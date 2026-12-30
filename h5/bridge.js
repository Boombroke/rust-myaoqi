(function () {
  "use strict";

  var VERSION = "0.2.0";
  if (window.__AOQI_RUST__ && window.__AOQI_RUST__.version === VERSION) {
    return JSON.stringify(window.__AOQI_RUST__.health());
  }

  function pack(ok, data, error) {
    var out = { ok: !!ok, bridge: VERSION };
    if (data !== undefined && data !== null) out.data = data;
    if (error !== undefined && error !== null) out.error = String(error);
    return JSON.stringify(out);
  }

  function svc(name) {
    if (!window.AQLib || !AQLib.ServiceContainer || !AQLib.ServiceConfig) {
      throw new Error("AQLib is not ready");
    }
    var cls = AQLib.ServiceConfig[name];
    if (!cls) throw new Error("unknown service: " + name);
    var instance = AQLib.ServiceContainer.getService(cls);
    if (!instance) throw new Error("service unavailable: " + name);
    return instance;
  }

  function canvasSummary() {
    var out = [];
    var list = document.querySelectorAll("canvas");
    for (var i = 0; i < list.length; i++) {
      var c = list[i];
      out.push({
        id: c.id || "",
        width: c.width,
        height: c.height,
        visible: !!(c.offsetWidth || c.offsetHeight || c.getClientRects().length)
      });
    }
    return out;
  }

  function health() {
    var pageText = "";
    try { pageText = (document.body && document.body.innerText) || ""; } catch (_) {}
    var socketConnected = false;
    var servicesReady = false;
    try {
      var sc = window.AQLib && AQLib.SocketClient && AQLib.SocketClient.instance;
      socketConnected = !!(sc && sc.socketClient);
      servicesReady = !!(svc("DailyTaskService") && svc("DailyTaskService")._instance);
    } catch (_) {}
    return {
      ok: true,
      bridge: VERSION,
      url: String(location.href),
      title: String(document.title || ""),
      ready: String(document.readyState || ""),
      hasAQLib: typeof AQLib === "object",
      hasLaya: typeof Laya === "object",
      hasSocket: !!(window.AQLib && AQLib.SocketClient && AQLib.SocketClient.instance),
      socketConnected: socketConnected,
      servicesReady: servicesReady,
      canvases: canvasSummary(),
      pageHints: {
        loading: pageText.indexOf("正在加载") !== -1,
        login: pageText.indexOf("登录") !== -1,
        qq: pageText.indexOf("QQ") !== -1,
        wechat: pageText.indexOf("微信") !== -1
      }
    };
  }

  function safeNum(v) {
    return typeof v === "number" && isFinite(v) ? v : null;
  }

  function readTasks() {
    var t = svc("TaskService");
    var map = t.userTasks || (t._instance && t._instance.userTasks) || {};
    var ids = Object.keys(map);
    var rows = [];
    for (var i = 0; i < ids.length && i < 200; i++) {
      var task = map[ids[i]] || {};
      rows.push({
        id: ids[i],
        taskId: task.taskId,
        state: task.state,
        curStepId: task.curStepId
      });
    }
    return { count: ids.length, tasks: rows };
  }

  function socketState() {
    var sc = window.AQLib && AQLib.SocketClient && AQLib.SocketClient.instance;
    if (!sc) return { available: false };
    var out = { available: true };
    try {
      var sock = sc.socketClient || sc._socket || sc.socket;
      out.transportPresent = !!sc.socketClient;
      if (sock) {
        out.connected = typeof sock.connected === "boolean" ? sock.connected : undefined;
        out.readyState = typeof sock.readyState === "number" ? sock.readyState : undefined;
      }
      out.hasSend = typeof sc.sendXtMessage === "function";
    } catch (e) {
      out.error = String(e);
    }
    return out;
  }

  function sendXt(args) {
    var ext = String(args.ext || "");
    var cmd = String(args.cmd || "");
    if (!ext || !cmd) throw new Error("ext and cmd are required");
    var sc = window.AQLib && AQLib.SocketClient && AQLib.SocketClient.instance;
    if (!sc || typeof sc.sendXtMessage !== "function") {
      throw new Error("AQLib.SocketClient.instance.sendXtMessage is unavailable");
    }
    var params = args.params === undefined || args.params === null ? {} : args.params;
    sc.sendXtMessage(ext, cmd, params);
    return { sent: true, ext: ext, cmd: cmd };
  }

  function exec(cmd, args) {
    args = args || {};
    try {
      if (cmd === "status" || cmd === "health") return pack(true, health());
      if (!window.AQLib || !AQLib.ServiceContainer || !AQLib.ServiceConfig) {
        return pack(false, null, "AQLib is not ready (page still loading or not logged in)");
      }

      if (cmd === "open_daily") {
        var tab = typeof args.tab === "number" ? args.tab : -1;
        svc("DailyTaskService").showDailyTaskPanel(tab);
        return pack(true, { command: cmd, tab: tab });
      }
      if (cmd === "open_arena") {
        svc("ArenaService").showArenaPanel(null);
        return pack(true, { command: cmd });
      }
      if (cmd === "open_arena_rank") {
        svc("ArenaService").showArenaKingPanel();
        return pack(true, { command: cmd });
      }
      if (cmd === "open_arena_exchange") {
        svc("ArenaService").showArenaHonourExchange();
        return pack(true, { command: cmd });
      }
      if (cmd === "enter_farm") {
        var farmName = args.name ? String(args.name) : null;
        svc("FarmService").enterFarm(farmName);
        return pack(true, { command: cmd, name: farmName });
      }
      if (cmd === "open_chat") {
        var channel = args.channel ? String(args.channel) : "";
        svc("ControlBarService").showChatPanel(channel);
        return pack(true, { command: cmd, channel: channel });
      }
      if (cmd === "read_tasks" || cmd === "task.load") {
        if (cmd === "task.load") {
          var sent = sendXt({ ext: "TaskExtension", cmd: "6_0", params: {} });
          return pack(true, { command: cmd, request: sent });
        }
        var data = readTasks();
        return pack(true, data);
      }
      if (cmd === "read_daily") {
        var ds = svc("DailyTaskService");
        var n = ds.getFinishedTasksNum();
        return pack(true, { finishedTasks: safeNum(n), rawType: typeof n });
      }
      if (cmd === "read_state") {
        var battle = svc("BattleService");
        var state = {
          page: health(),
          socket: socketState(),
          battle: {
            fighting: !!battle.isFighting(),
            simpleRes: !!battle.getSimpleResState()
          },
          tasks: readTasks()
        };
        return pack(true, state);
      }
      if (cmd === "simple_battle_on" || cmd === "simple_battle_off" || cmd === "simple_battle") {
        var battleSvc = svc("BattleService");
        var enabled = cmd === "simple_battle_on" ? true :
          (cmd === "simple_battle_off" ? false : !!args.enabled);
        battleSvc.setForceSimpleBattleRes(enabled);
        return pack(true, { simpleRes: !!battleSvc.getSimpleResState(), requested: enabled });
      }
      if (cmd === "xt_send") {
        return pack(true, sendXt(args));
      }

      return pack(false, null, "unknown command: " + cmd);
    } catch (e) {
      return pack(false, null, (e && (e.stack || e.message)) || String(e));
    }
  }

  var bridge = {
    version: VERSION,
    installedAt: Date.now(),
    health: health,
    exec: exec,
    readTasks: readTasks,
    socketState: socketState,
    sendXt: sendXt
  };
  window.__AOQI_RUST__ = bridge;
  return JSON.stringify(bridge.health());
})()
