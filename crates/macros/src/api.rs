//! The API of macros: what the Luau of their steps finds in its globals (see
//! `compile.rs`).
//!
//! Everything that waits for the game is asynchronous on the Rust side: a macro waiting for
//! its character to arrive somewhere holds no thread.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use mlua::{
    Error as LuaError, Function, IntoLuaMulti, Lua, LuaSerdeExt, MultiValue, Result as LuaResult, Table, Value, Variadic,
    serde::SerializeOptions,
};
use nosvibebot_configs::{
    bot::{BotConfig, CombatConfig},
    macros::{BotHelp, CLEAR_SECONDS, LogLevel, Permission, SPAWN_SECONDS},
};
use nosvibebot_game::{
    CompanionKind, Entity, EntityKey, EntityType, InventoryItem, Monster, Npc, Portal, Position, Skill, SkillTarget,
    packets::PacketDirection,
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;

use super::{
    ctx::{Ctx, Exit},
    timespace::Starter,
};
use nosvibebot_bot::{
    Directive,
    rules::{Fight, Situation, distance, may_attack, pick_target, resolve_token_skill},
};
use nosvibebot_gamefiles::{MAX_LEG, MapGrid, Spot};
use nosvibebot_link::api;

/// How often waiting functions look at the game again.
const POLL: Duration = Duration::from_millis(150);
/// A walk is ordered again when the character has not moved for this long.
const WALK_RETRY: Duration = Duration::from_millis(600);
/// How often in a row the game may find no way before `walk_to` gives up.
const MAX_WALK_FAILURES: u32 = 5;
const WALK_TIMEOUT: Duration = Duration::from_secs(120);
/// A point of a path the character passes through counts as reached this many cells before
/// it, so that it walks on without stopping.
const PASS_DISTANCE: f32 = 3.5;
/// How long the game gets to change the map once the character stands on a portal.
const PORTAL_TIME: Duration = Duration::from_secs(4);
/// How often the character walks off a portal and back on when it did not take it.
const PORTAL_STEPS_AGAIN: u32 = 3;
/// How long stepping next to a cell may take.
const STEP_OFF_TIME: Duration = Duration::from_secs(5);
/// How long a picked up item may still lie there.
const PICKUP_TIME: Duration = Duration::from_secs(4);
/// How long walking to an item to pick up may take.
const PICKUP_WALK_TIME: Duration = Duration::from_secs(15);
/// How near an item the character stands before it picks it up.
const PICKUP_REACH: f32 = 1.0;
const KILL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a cast gets to start before the next one.
const CAST_TIME: Duration = Duration::from_millis(600);
/// An area is clear once no monster has been in it for this long.
const CLEAR_TIME: Duration = Duration::from_secs(1);
/// "Enemies in reach" counts at least this far, for skills with a short reach.
const MIN_REACH: f32 = 2.0;

/// How game data becomes Lua tables: absent fields are absent, not `null`.
fn options() -> SerializeOptions {
    SerializeOptions::new().serialize_none_to_null(false).serialize_unit_to_null(false).set_array_metatable(false)
}

fn to_lua<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> LuaResult<Value> {
    lua.to_value_with(value, options())
}

fn runtime(message: impl Into<String>) -> LuaError {
    LuaError::runtime(message.into())
}

/// Puts the whole API into the globals of a Luau state.
pub fn install(lua: &Lua, ctx: Arc<Ctx>) -> LuaResult<()> {
    let globals = lua.globals();
    install_flow(lua, &globals, &ctx)?;
    for pair in game_api(lua, &ctx, true)?.pairs::<String, Value>() {
        let (name, value) = pair?;
        globals.set(name, value)?;
    }
    install_party(lua, &globals, &ctx)?;
    install_team(lua, &globals, &ctx)?;
    Ok(())
}

/// Registers an asynchronous function under `name`.
fn add<A, R, F, Fut>(lua: &Lua, table: &Table, name: &str, ctx: &Arc<Ctx>, function: F) -> LuaResult<()>
where
    A: mlua::FromLuaMulti + Send + 'static,
    R: IntoLuaMulti + Send + 'static,
    F: Fn(Lua, Arc<Ctx>, A) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = LuaResult<R>> + Send + 'static,
{
    let ctx = ctx.clone();
    table.set(
        name,
        lua.create_async_function(move |lua, args: A| {
            // Calling the API is waiting: only what a macro computes in between counts.
            ctx.guard.waited();
            let call = function(lua, ctx.clone(), args);
            let ctx = ctx.clone();
            async move {
                let result = call.await;
                ctx.guard.waited();
                result
            }
        })?,
    )
}

/// Registers a function that does not wait for anything.
fn add_sync<A, R, F>(lua: &Lua, table: &Table, name: &str, ctx: &Arc<Ctx>, function: F) -> LuaResult<()>
where
    A: mlua::FromLuaMulti,
    R: IntoLuaMulti,
    F: Fn(&Lua, &Ctx, A) -> LuaResult<R> + Send + Sync + 'static,
{
    let ctx = ctx.clone();
    table.set(name, lua.create_function(move |lua, args: A| function(lua, &ctx, args))?)
}

// ---- waiting, ending, logging --------------------------------------------------------

/// A random number from `min` to `max` (either way round), for waits that are not always
/// the same. Not for anything that must be unguessable.
pub(super) fn between(min: f64, max: f64) -> f64 {
    use std::hash::{BuildHasher, Hasher};
    // Every RandomState has keys of its own; hashing the time with them is random enough.
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_nanos()));
    let unit = (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64;
    let (low, high) = if min <= max { (min, max) } else { (max, min) };
    low + (high - low) * unit
}

fn install_flow(lua: &Lua, globals: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    add(lua, globals, "wait", ctx, |_, ctx, (seconds, max): (f64, Option<f64>)| async move {
        ensure_finite(seconds, "wait() takes a number of seconds")?;
        let seconds = match max {
            Some(max) => {
                ensure_finite(max, "wait(min, max) takes two numbers of seconds")?;
                between(seconds, max)
            }
            None => seconds,
        };
        ctx.sleep(seconds_of(seconds)).await;
        Ok(())
    })?;
    add(lua, globals, "wait_until", ctx, |_, ctx, (check, timeout): (Function, Option<f64>)| async move {
        let deadline = deadline(timeout)?;
        loop {
            let holds: Value = check.call_async(()).await?;
            if !matches!(holds, Value::Nil | Value::Boolean(false)) {
                return Ok(true);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(false);
            }
            ctx.sleep(POLL).await;
        }
    })?;
    add_sync(lua, globals, "stop", ctx, |_, _, message: Option<String>| -> LuaResult<()> { Err(LuaError::external(Exit::Stop(message))) })?;
    add_sync(lua, globals, "fail", ctx, |_, _, message: Option<String>| -> LuaResult<()> {
        Err(LuaError::external(Exit::Fail(message.unwrap_or_else(|| "the macro failed".into()))))
    })?;
    for (name, level) in [("print", LogLevel::Info), ("log", LogLevel::Info), ("warn", LogLevel::Warn), ("notify", LogLevel::Notify)] {
        add_sync(lua, globals, name, ctx, move |_, ctx, values: Variadic<Value>| {
            let parts: LuaResult<Vec<String>> = values.iter().map(Value::to_string).collect();
            ctx.log(level, parts?.join(" "));
            Ok(())
        })?;
    }
    add_sync(lua, globals, "elapsed", ctx, |_, ctx, ()| Ok(ctx.started.elapsed().as_secs_f64()))?;
    add_sync(lua, globals, "compare", ctx, |_, _, (value, op, number): (Option<f64>, String, f64)| {
        let Some(value) = value else { return Ok(false) };
        Ok(match op.as_str() {
            "<" => value < number,
            "<=" => value <= number,
            "==" => value == number,
            "~=" | "!=" => value != number,
            ">=" => value >= number,
            ">" => value > number,
            other => return Err(runtime(format!("compare() does not know '{other}': use <, <=, ==, ~=, >= or >"))),
        })
    })?;
    add_sync(lua, globals, "distance", ctx, |_, _, args: MultiValue| {
        let mut args = Args::new(args);
        let (a, b) = (args.cell("distance()")?, args.cell("distance()")?);
        Ok(distance(a, b))
    })?;
    add_sync(lua, globals, "__step", ctx, |_, ctx, step: u32| {
        if let Some(at) = ctx.run.as_ref().and_then(|run| run.steps.get(ctx.character)) {
            at.store(step, std::sync::atomic::Ordering::Relaxed);
            ctx.client.touch();
        }
        Ok(())
    })?;
    add(lua, globals, "sync", ctx, |_, ctx, name: String| async move {
        if let Some(run) = &ctx.run {
            run.syncs.meet(&name, ctx.character).await;
        }
        Ok(())
    })?;
    let depth = Arc::new(std::sync::atomic::AtomicU32::new(0));
    add(lua, globals, "run_macro", ctx, move |lua, ctx, (macro_id, retries): (String, Option<u32>)| {
        let depth = depth.clone();
        async move {
            const MAX_DEPTH: u32 = 8;
            let current = depth.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            struct DepthGuard(Arc<std::sync::atomic::AtomicU32>);
            impl Drop for DepthGuard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = DepthGuard(depth);
            if current >= MAX_DEPTH {
                return Err(runtime(format!("run_macro(): recursion depth exceeded ({MAX_DEPTH})")));
            }
            let Some(cfg) = ctx.host.stored_config(&macro_id) else {
                ctx.log(LogLevel::Warn, format!("Sub-macro '{macro_id}' was not found in the library"));
                return Ok(false);
            };
            let nosvibebot_configs::config::ConfigBody::Macro(sub) = cfg.body else {
                ctx.log(LogLevel::Warn, format!("Config '{}' is not a macro", cfg.name));
                return Ok(false);
            };
            let Some(first_char) = sub.characters.first() else {
                return Ok(true);
            };
            let code = super::compile::to_lua_inline(first_char.program.steps());
            if code.contains("quests.") || code.contains("npc_quests") {
                ctx.ensure_quest_capture();
            }
            let max_retries = retries.unwrap_or(0);
            for attempt in 0..=max_retries {
                if attempt == 0 {
                    ctx.log(LogLevel::Info, format!("Running sub-macro '{}'…", cfg.name));
                } else {
                    ctx.log(LogLevel::Info, format!("Retrying sub-macro '{}' ({attempt}/{max_retries})…", cfg.name));
                }
                match lua.load(&code).set_name(format!("sub-macro:{}", cfg.name)).exec_async().await {
                    Ok(()) => return Ok(true),
                    Err(err) => {
                        if ctx.guard.stopped() || matches!(err.downcast_ref::<Exit>(), Some(Exit::Stop(_))) {
                            return Err(err);
                        }
                        if attempt < max_retries {
                            ctx.log(
                                LogLevel::Warn,
                                format!("Sub-macro '{}' failed (attempt {}/{}): {err} — retrying…", cfg.name, attempt + 1, max_retries + 1),
                            );
                            ctx.sleep(Duration::from_millis(1500)).await;
                        } else {
                            return Err(err);
                        }
                    }
                }
            }
            Ok(true)
        }
    })?;
    Ok(())
}

fn ensure_finite(value: f64, message: &str) -> LuaResult<()> {
    match value.is_finite() {
        true => Ok(()),
        false => Err(runtime(message)),
    }
}

/// The longest a macro can wait for anything at once: what is longer (or endless) counts
/// as this, which a `Duration` and a point in time can still hold.
const LONGEST_SECONDS: f64 = 365.0 * 24.0 * 3600.0;

/// A time a macro gave in seconds, whatever number it is: none for a negative one or one
/// that is no number, `LONGEST_SECONDS` for one too long to count.
// Not `clamp`, which answers what is no number with itself, and that has no `Duration`.
#[allow(clippy::manual_clamp)]
fn seconds_of(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.max(0.0).min(LONGEST_SECONDS))
}

/// When a wait of `timeout` seconds ends; `None` for no timeout.
fn deadline(timeout: Option<f64>) -> LuaResult<Option<Instant>> {
    match timeout {
        None => Ok(None),
        Some(seconds) if seconds.is_finite() && seconds >= 0.0 => Ok(Some(Instant::now() + seconds_of(seconds))),
        Some(_) => Err(runtime("a timeout is a number of seconds")),
    }
}

// ---- arguments -------------------------------------------------------------------------

/// The arguments of a call, taken one after the other.
struct Args(std::collections::VecDeque<Value>);

impl Args {
    fn new(values: MultiValue) -> Self {
        Self(values.into_iter().collect())
    }

    fn next(&mut self) -> Value {
        self.0.pop_front().unwrap_or(Value::Nil)
    }

    /// A cell: `x, y`, or a table with `x` and `y`, or anything with a `position`.
    fn cell(&mut self, what: &str) -> LuaResult<Position> {
        match self.next() {
            Value::Table(table) => cell_of(&table).ok_or_else(|| runtime(format!("{what}: this table is not a cell"))),
            first => {
                let x = number(&first);
                let y = number(&self.next());
                match (x, y) {
                    (Some(x), Some(y)) => Ok(Position { x: coordinate(x)?, y: coordinate(y)? }),
                    _ => Err(runtime(format!("{what} takes a cell: x, y or a table with x and y"))),
                }
            }
        }
    }

    fn table(&mut self) -> Option<Table> {
        match self.next() {
            Value::Table(table) => Some(table),
            _ => None,
        }
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

fn coordinate(value: f64) -> LuaResult<u16> {
    match value.is_finite() && (0.0..=f64::from(u16::MAX)).contains(&value) {
        true => Ok(value.round() as u16),
        false => Err(runtime(format!("{value} is not a cell of a map"))),
    }
}

fn cell_of(table: &Table) -> Option<Position> {
    let x = number(&table.get::<Value>("x").ok()?);
    let y = number(&table.get::<Value>("y").ok()?);
    match (x, y) {
        (Some(x), Some(y)) => Some(Position { x: coordinate(x).ok()?, y: coordinate(y).ok()? }),
        _ => table.get::<Table>("position").ok().and_then(|position| cell_of(&position)),
    }
}

/// The entity an argument names: a table of one (with its `type` and `id`), or an id of
/// the kind `kind`.
fn entity_key(value: &Value, kind: EntityType, what: &str) -> LuaResult<EntityKey> {
    match value {
        Value::Table(table) => {
            let id = number(&table.get::<Value>("id")?).ok_or_else(|| runtime(format!("{what}: the table has no id")))?;
            let kind = match table.get::<Option<String>>("type")?.as_deref() {
                None => kind,
                Some("monster") => EntityType::Monster,
                Some("npc") => EntityType::Npc,
                Some("player") => EntityType::Player,
                Some("item") => EntityType::Item,
                Some(other) => return Err(runtime(format!("{what}: '{other}' is not a kind of entity"))),
            };
            Ok(EntityKey { kind, id: id as u32 })
        }
        value => match number(value) {
            Some(id) => Ok(EntityKey { kind, id: id as u32 }),
            None => Err(runtime(format!("{what} takes an entity, or its id"))),
        },
    }
}

/// An item or a skill named by its vnum or by its name (exactly, ignoring case, or else
/// a part of it).
enum Named {
    Vnum(u32),
    Name(String),
}

impl Named {
    fn from(value: &Value, what: &str) -> LuaResult<Self> {
        if let Some(vnum) = number(value) {
            return Ok(Self::Vnum(vnum as u32));
        }
        match value {
            Value::String(name) => Ok(Self::Name(name.to_str()?.to_lowercase())),
            Value::Table(table) => match number(&table.get::<Value>("vnum")?) {
                Some(vnum) => Ok(Self::Vnum(vnum as u32)),
                None => Err(runtime(format!("{what}: the table has no vnum"))),
            },
            _ => Err(runtime(format!("{what} takes a vnum or a name"))),
        }
    }

    /// The first of `things` this names.
    fn find<'a, T>(&self, things: &'a [T], vnum: impl Fn(&T) -> u32, name: impl Fn(&T) -> &str) -> Option<&'a T> {
        match self {
            Self::Vnum(wanted) => things.iter().find(|thing| vnum(thing) == *wanted),
            Self::Name(wanted) => things
                .iter()
                .find(|thing| name(thing).to_lowercase() == *wanted)
                .or_else(|| things.iter().find(|thing| name(thing).to_lowercase().contains(wanted.as_str()))),
        }
    }

    fn matches(&self, vnum: u32, name: &str) -> bool {
        match self {
            Self::Vnum(wanted) => vnum == *wanted,
            Self::Name(wanted) => name.to_lowercase() == *wanted,
        }
    }
}

// ---- looking around ------------------------------------------------------------------------

/// Which entities a query is about. Every field may be left out.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filter {
    /// At most this many cells away from `from`.
    radius: Option<f64>,
    /// Where distances are measured from; the character by default.
    from: Option<CellArg>,
    /// Only of these kinds.
    vnum: OneOrMany,
    /// Only with this in their name, ignoring case.
    name: Option<String>,
    /// Only bosses (`true`), or no bosses (`false`).
    boss: Option<bool>,
    hp_below: Option<f64>,
    hp_above: Option<f64>,
    /// Monsters: only those the bot's combat config lets it attack.
    attackable: bool,
    /// Items: also those dropped for somebody else.
    others: bool,
    /// The nearest this many.
    limit: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct CellArg {
    x: f64,
    y: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    #[default]
    None,
    One(f64),
    Many(Vec<f64>),
}

impl OneOrMany {
    fn admits(&self, vnum: u32) -> bool {
        match self {
            Self::None => true,
            Self::One(one) => *one as u32 == vnum,
            Self::Many(many) => many.is_empty() || many.iter().any(|wanted| *wanted as u32 == vnum),
        }
    }
}

impl Filter {
    fn from_lua(lua: &Lua, value: Option<Table>) -> LuaResult<Self> {
        match value {
            None => Ok(Self::default()),
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("not a filter: {e}"))),
        }
    }

    fn center(&self, player: Position) -> LuaResult<Position> {
        match &self.from {
            Some(cell) => Ok(Position { x: coordinate(cell.x)?, y: coordinate(cell.y)? }),
            None => Ok(player),
        }
    }

    fn admits(&self, vnum: u32, name: &str, hp: Option<u8>) -> bool {
        self.vnum.admits(vnum)
            && self.name.as_ref().is_none_or(|part| name.to_lowercase().contains(&part.to_lowercase()))
            && self.hp_below.is_none_or(|below| hp.is_some_and(|hp| f64::from(hp) < below))
            && self.hp_above.is_none_or(|above| hp.is_some_and(|hp| f64::from(hp) > above))
    }
}

/// What can be looked for on the map.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Monsters,
    Players,
    Npcs,
    Items,
}

/// The entities of a kind that pass `filter`, the nearest first, each with its distance.
async fn query(ctx: &Ctx, kind: Kind, filter: &Filter) -> LuaResult<Vec<(f32, Entity)>> {
    let player = ctx.player().await?;
    let center = filter.center(player.position)?;
    let combat = match filter.attackable {
        true => Some(ctx.host.bot_config(&ctx.client_id).combat),
        false => None,
    };
    let mut found: Vec<(f32, Entity)> = ctx
        .entities()
        .await?
        .into_iter()
        .filter(|entity| match (kind, entity) {
            (Kind::Monsters, Entity::Monster(monster)) => {
                monster.hp.percent > 0
                    && filter.admits(u32::from(monster.vnum), &monster.name, Some(monster.hp.percent))
                    && filter.boss.is_none_or(|boss| boss == monster.is_boss)
                    && combat.as_ref().is_none_or(|combat| may_attack(combat, monster))
            }
            (Kind::Players, Entity::Player(other)) => other.id != player.id && filter.admits(other.id, &other.name, Some(other.hp.percent)),
            (Kind::Npcs, Entity::Npc(npc)) => filter.admits(u32::from(npc.vnum), &npc.name, Some(npc.hp.percent)),
            (Kind::Items, Entity::Item(item)) => {
                filter.admits(u32::from(item.vnum), &item.name, None)
                    && (filter.others || item.owner_id.is_none_or(|owner| owner == player.id))
            }
            _ => false,
        })
        .map(|entity| (distance(entity.position(), center), entity))
        .filter(|(far, _)| filter.radius.is_none_or(|radius| f64::from(*far) <= radius))
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    if let Some(limit) = filter.limit {
        found.truncate(limit.max(0.0) as usize);
    }
    Ok(found)
}

/// An entity as a Lua table, with its `distance` from where it was looked for.
fn entity_table(lua: &Lua, (far, entity): &(f32, Entity)) -> LuaResult<Value> {
    let value = to_lua(lua, entity)?;
    if let Value::Table(table) = &value {
        table.set("distance", f64::from(*far))?;
    }
    Ok(value)
}

fn entity_list(lua: &Lua, found: &[(f32, Entity)]) -> LuaResult<Table> {
    lua.create_sequence_from(found.iter().map(|entry| entity_table(lua, entry)).collect::<LuaResult<Vec<_>>>()?)
}

/// The monsters the bot may attack within `radius` cells of the character (the combat
/// config's radius by default).
async fn enemies(ctx: &Ctx, radius: Option<f64>) -> LuaResult<Vec<(f32, Entity)>> {
    let radius = radius.unwrap_or_else(|| f64::from(ctx.host.bot_config(&ctx.client_id).combat.radius));
    let filter = Filter { radius: Some(radius), attackable: true, ..Filter::default() };
    query(ctx, Kind::Monsters, &filter).await
}

fn install_queries(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    for (plural, single, count, kind) in [
        ("monsters", "nearest_monster", "count_monsters", Kind::Monsters),
        ("players", "nearest_player", "count_players", Kind::Players),
        ("npcs", "nearest_npc", "count_npcs", Kind::Npcs),
        ("ground_items", "nearest_ground_item", "count_ground_items", Kind::Items),
    ] {
        add(lua, api, plural, ctx, move |lua, ctx, filter: Option<Table>| async move {
            let filter = Filter::from_lua(&lua, filter)?;
            entity_list(&lua, &query(&ctx, kind, &filter).await?)
        })?;
        add(lua, api, single, ctx, move |lua, ctx, filter: Option<Table>| async move {
            let filter = Filter::from_lua(&lua, filter)?;
            match query(&ctx, kind, &filter).await?.first() {
                Some(nearest) => entity_table(&lua, nearest),
                None => Ok(Value::Nil),
            }
        })?;
        add(lua, api, count, ctx, move |lua, ctx, filter: Option<Table>| async move {
            let filter = Filter::from_lua(&lua, filter)?;
            Ok(query(&ctx, kind, &filter).await?.len())
        })?;
    }
    add(lua, api, "enemies", ctx, |lua, ctx, radius: Option<f64>| async move { entity_list(&lua, &enemies(&ctx, radius).await?) })?;
    add(lua, api, "count_enemies", ctx, |_, ctx, radius: Option<f64>| async move { Ok(enemies(&ctx, radius).await?.len()) })?;
    add(lua, api, "nearest_enemy", ctx, |lua, ctx, radius: Option<f64>| async move {
        match enemies(&ctx, radius).await?.first() {
            Some(nearest) => entity_table(&lua, nearest),
            None => Ok(Value::Nil),
        }
    })?;
    add(lua, api, "entity", ctx, |lua, ctx, (kind, id): (String, u32)| async move {
        let kind: EntityType = serde_json::from_value(serde_json::Value::String(kind.clone()))
            .map_err(|_| runtime(format!("'{kind}' is not a kind of entity: monster, player, npc or item")))?;
        let player = ctx.player().await?;
        let found = ctx.entities().await?.into_iter().find(|entity| entity.key() == EntityKey { kind, id });
        match found {
            Some(entity) => entity_table(&lua, &(distance(entity.position(), player.position), entity)),
            None => Ok(Value::Nil),
        }
    })?;
    Ok(())
}

// ---- the character -----------------------------------------------------------------------

/// How a walk ended.
#[derive(PartialEq, Eq)]
enum Walked {
    Arrived,
    /// The character is on another map now: it stepped on a portal on the way.
    MapChanged,
    Failed,
}

/// Picks `goal` if it is walkable on `grid`, otherwise the closest walkable cell within
/// `max_radius` cells (breaking ties by proximity to `here`). Handles NPCs and quest
/// objects placed on map edges or unwalkable tiles (e.g. `(14, 0)`).
fn walkable_goal(grid: &MapGrid, here: Position, goal: Position, max_radius: u16) -> Option<Spot> {
    if grid.is_walkable(goal.x, goal.y) {
        return Some((goal.x, goal.y));
    }
    let mut best: Option<(u32, u32, Spot)> = None;
    let r = i32::from(max_radius.max(2));
    for dy in -r..=r {
        for dx in -r..=r {
            let Ok(x) = u16::try_from(i32::from(goal.x) + dx) else { continue };
            let Ok(y) = u16::try_from(i32::from(goal.y) + dy) else { continue };
            if !grid.is_walkable(x, y) {
                continue;
            }
            let d_goal = (dx * dx + dy * dy) as u32;
            let hx = i32::from(x) - i32::from(here.x);
            let hy = i32::from(y) - i32::from(here.y);
            let d_here = (hx * hx + hy * hy) as u32;
            let key = (d_goal, d_here, (x, y));
            if best.is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, _, spot)| spot)
}

/// Walks the character to `goal` and waits until it is at most `tolerance` cells from it.
/// Uses the map's A* walk grid (`MapGrid::way_avoiding`) whenever `goal` is farther than
/// [`MAX_LEG`] or blocked by walls, since NosTale's built-in client walk only pathfinds over
/// short straight distances.
async fn walk_until(ctx: &Ctx, goal: Position, tolerance: f32, timeout: Duration) -> LuaResult<Walked> {
    let deadline = Instant::now() + timeout;
    let map = ctx.map().await?;
    let here = ctx.player().await?.position;
    if distance(here, goal) <= tolerance {
        return Ok(Walked::Arrived);
    }

    let grid = ctx.host.grid(&ctx.client_id, map.id).await;
    ctx.guard.waited();

    if let Some(grid) = grid {
        let chebyshev = here.x.abs_diff(goal.x).max(here.y.abs_diff(goal.y));
        let direct_ok = chebyshev <= MAX_LEG && grid.in_sight((here.x, here.y), (goal.x, goal.y));
        if !direct_ok {
            let other_portals: Vec<_> = map.portals.iter().map(|p| p.area).filter(|area| !area.contains(goal)).collect();
            let on_portal = |(x, y): Spot| other_portals.iter().any(|area| area.contains(Position { x, y }));

            for _replan in 0..3 {
                let (Ok(player), Ok(now_on)) = (ctx.player().await, ctx.map().await) else {
                    if Instant::now() >= deadline {
                        return Ok(Walked::Failed);
                    }
                    ctx.sleep(POLL).await;
                    continue;
                };
                if now_on.id != map.id {
                    return Ok(Walked::MapChanged);
                }
                let pos = player.position;
                if distance(pos, goal) <= tolerance {
                    return Ok(Walked::Arrived);
                }
                let search_r = (tolerance.ceil() as u16).max(2);
                let Some(target_spot) = walkable_goal(&grid, pos, goal, search_r) else {
                    break;
                };
                let Some(legs) = grid.way_avoiding((pos.x, pos.y), target_spot, on_portal) else {
                    break;
                };
                if legs.is_empty() {
                    break;
                }
                let last = legs.len() - 1;
                let mut stalled = false;
                for (index, (lx, ly)) in legs.into_iter().enumerate() {
                    let leg_pos = Position { x: lx, y: ly };
                    let leg_tol = if index == last { if leg_pos == goal { tolerance } else { tolerance.min(1.0) } } else { PASS_DISTANCE };
                    match walk_direct(ctx, map.id, leg_pos, leg_tol, deadline).await? {
                        Walked::Arrived => {}
                        Walked::MapChanged => return Ok(Walked::MapChanged),
                        Walked::Failed => {
                            stalled = true;
                            break;
                        }
                    }
                }
                if !stalled {
                    // Check if we're within tolerance of the original goal (or finish the final step directly).
                    if ctx.map().await.is_ok_and(|m| m.id != map.id) {
                        return Ok(Walked::MapChanged);
                    }
                    if ctx.player().await.is_ok_and(|p| distance(p.position, goal) <= tolerance) {
                        return Ok(Walked::Arrived);
                    }
                    return walk_direct(ctx, map.id, goal, tolerance, deadline).await;
                }
                if Instant::now() >= deadline {
                    return Ok(Walked::Failed);
                }
            }
        }
    }

    walk_direct(ctx, map.id, goal, tolerance, deadline).await
}

/// Walks straight toward `goal` using the game's native click-to-walk until within `tolerance`.
async fn walk_direct(ctx: &Ctx, map: u32, goal: Position, tolerance: f32, deadline: Instant) -> LuaResult<Walked> {
    let mut ordered: Option<(Instant, Position)> = None;
    let mut failures = 0;
    loop {
        let (Ok(player), Ok(now_on)) = (ctx.player().await, ctx.map().await) else {
            // Between two maps, the game has no character for a moment.
            if Instant::now() >= deadline {
                return Ok(Walked::Failed);
            }
            ctx.sleep(POLL).await;
            continue;
        };
        if now_on.id != map {
            return Ok(Walked::MapChanged);
        }
        let here = player.position;
        if distance(here, goal) <= tolerance {
            return Ok(Walked::Arrived);
        }
        if Instant::now() >= deadline {
            return Ok(Walked::Failed);
        }
        let order = match ordered {
            None => true,
            Some((at, from)) => at.elapsed() >= WALK_RETRY && (from == here || player.destination.is_none()),
        };
        if order {
            match ctx.act::<api::player::Walk>(api::Cell { x: goal.x, y: goal.y }).await? {
                Some(false) => failures += 1,
                Some(true) => failures = 0,
                None => {}
            }
            if failures >= MAX_WALK_FAILURES {
                return Ok(Walked::Failed);
            }
            ordered = Some((Instant::now(), here));
        } else if let Some((_, from)) = ordered
            && from != here
        {
            ordered = Some((Instant::now(), here));
        }
        ctx.sleep(POLL).await;
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WalkOptions {
    timeout: Option<f64>,
    tolerance: Option<f64>,
}

fn install_player(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let player = lua.create_table()?;
    add(lua, &player, "get", ctx, |lua, ctx, ()| async move {
        // Like the entities of the queries, so that it can be the target of a skill or an item.
        let value = to_lua(&lua, &ctx.player().await?)?;
        if let Value::Table(table) = &value {
            table.set("type", "player")?;
        }
        Ok(value)
    })?;
    add(lua, &player, "id", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.id) })?;
    add(lua, &player, "name", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.name) })?;
    add(lua, &player, "level", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.level) })?;
    add(lua, &player, "hero_level", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.hero_level) })?;
    add(lua, &player, "hp", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.hp.percent) })?;
    add(lua, &player, "mp", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.mp.percent) })?;
    add(lua, &player, "gold", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.gold.unwrap_or(0)) })?;
    add(lua, &player, "position", ctx, |_, ctx, ()| async move {
        let Position { x, y } = ctx.player().await?.position;
        Ok((x, y))
    })?;
    add(lua, &player, "is_resting", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.is_resting) })?;
    add(lua, &player, "is_moving", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.destination.is_some()) })?;
    add(lua, &player, "is_dead", ctx, |_, ctx, ()| async move { Ok(ctx.player().await?.hp.percent == 0) })?;
    add(lua, &player, "distance_to", ctx, |_, ctx, args: MultiValue| async move {
        let goal = Args::new(args).cell("player.distance_to()")?;
        Ok(distance(ctx.player().await?.position, goal))
    })?;
    add(lua, &player, "walk", ctx, |_, ctx, args: MultiValue| async move {
        let goal = Args::new(args).cell("player.walk()")?;
        Ok(ctx.act::<api::player::Walk>(api::Cell { x: goal.x, y: goal.y }).await?.unwrap_or(false))
    })?;
    add(lua, &player, "walk_to", ctx, |lua, ctx, args: MultiValue| async move {
        let mut args = Args::new(args);
        let goal = args.cell("player.walk_to()")?;
        let options: WalkOptions = match args.table() {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("player.walk_to(): {e}")))?,
            None => WalkOptions::default(),
        };
        let timeout = options.timeout.map_or(WALK_TIMEOUT, seconds_of);
        let tolerance = options.tolerance.unwrap_or(1.0) as f32;
        Ok(walk_until(&ctx, goal, tolerance, timeout).await? == Walked::Arrived)
    })?;
    add(lua, &player, "walk_path", ctx, |lua, ctx, (points, options): (Table, Option<Table>)| async move {
        let mut cells = Vec::new();
        for point in points.sequence_values::<Table>() {
            cells.push(cell_of(&point?).ok_or_else(|| runtime("player.walk_path() takes a list of cells"))?);
        }
        let options: WalkOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("player.walk_path(): {e}")))?,
            None => WalkOptions::default(),
        };
        let timeout = options.timeout.map_or(WALK_TIMEOUT, seconds_of);
        let last = cells.len().saturating_sub(1);
        for (index, cell) in cells.into_iter().enumerate() {
            // Points on the way are passed through; the last one is walked to.
            let tolerance = if index == last { options.tolerance.unwrap_or(1.0) as f32 } else { PASS_DISTANCE };
            if walk_until(&ctx, cell, tolerance, timeout).await? != Walked::Arrived {
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    add(lua, &player, "stop", ctx, |_, ctx, ()| async move { Ok(ctx.act::<api::player::Stop>(()).await?.is_some()) })?;
    add(lua, &player, "rest", ctx, |_, ctx, rest: Option<bool>| async move {
        Ok(ctx.act::<api::player::Rest>(api::player::RestParams { rest }).await?.is_some())
    })?;
    add(lua, &player, "pick_up", ctx, |_, ctx, item: Value| async move {
        let key = entity_key(&item, EntityType::Item, "player.pick_up()")?;
        pick_up(&ctx, key.id, None).await
    })?;
    add(lua, &player, "talk_to", ctx, |_, ctx, npc: Value| async move {
        let key = entity_key(&npc, EntityType::Npc, "player.talk_to()")?;
        Ok(ctx.act::<api::player::Collect>(api::player::CollectParams { id: key.id }).await?.is_some())
    })?;
    add(lua, &player, "target", ctx, |_, ctx, entity: Value| async move {
        let key = entity_key(&entity, EntityType::Monster, "player.target()")?;
        Ok(ctx.act::<api::player::Target>(key).await?.is_some())
    })?;
    api.set("player", player)
}

/// Picks up an item and waits until it is gone from the map: walks next to it and sends
/// what a click on it there sends, `get 1 <character id> <item id>`. As for the levers of
/// time-spaces (see `pull_lever`), the game's own pick-up (`player.pickUp`) does nothing
/// when it is called from outside the game's code. With `until`, all of it is over by then:
/// the character stops where it is, and nothing is asked of the server any more.
async fn pick_up(ctx: &Ctx, id: u32, until: Option<Instant>) -> LuaResult<bool> {
    let left = |most: Duration| until.map_or(most, |until| until.saturating_duration_since(Instant::now()).min(most));
    let key = EntityKey { kind: EntityType::Item, id };
    let Some(position) = ctx.entities().await?.iter().find(|entity| entity.key() == key).map(Entity::position) else { return Ok(false) };
    let walked = walk_until(ctx, position, PICKUP_REACH, left(PICKUP_WALK_TIME)).await?;
    if until.is_some_and(|until| Instant::now() >= until) {
        if walked != Walked::Arrived {
            ctx.act::<api::player::Stop>(()).await?;
        }
        return Ok(false);
    }
    if walked != Walked::Arrived {
        return Ok(false);
    }
    let me = ctx.player().await?.id;
    if !send(ctx, &format!("get 1 {me} {id}")).await? {
        return Ok(false);
    }
    let (started, wait) = (Instant::now(), left(PICKUP_TIME));
    while started.elapsed() < wait {
        ctx.sleep(POLL).await;
        if !ctx.entities().await?.iter().any(|entity| entity.key() == key) {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---- the map ---------------------------------------------------------------------------------

fn install_map(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let map = lua.create_table()?;
    add(lua, &map, "id", ctx, |_, ctx, ()| async move { Ok(ctx.map().await?.id) })?;
    add(lua, &map, "name", ctx, |_, ctx, ()| async move { Ok(ctx.map().await?.name) })?;
    add(lua, &map, "get", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.map().await?) })?;
    add(lua, &map, "portals", ctx, |lua, ctx, ()| async move { portal_list(&lua, &ctx).await })?;
    add(lua, &map, "portal_to", ctx, |lua, ctx, map_id: u32| async move {
        let portals = sorted_portals(&ctx).await?;
        match portals.iter().find(|(_, portal)| portal.target_map == Some(map_id)) {
            Some(portal) => portal_table(&lua, portal),
            None => Ok(Value::Nil),
        }
    })?;
    add(lua, &map, "nearest_portal", ctx, |lua, ctx, ()| async move {
        match sorted_portals(&ctx).await?.first() {
            Some(portal) => portal_table(&lua, portal),
            None => Ok(Value::Nil),
        }
    })?;
    add(lua, &map, "use_portal", ctx, |_, ctx, target: Value| async move { use_portal(&ctx, target).await })?;
    add(lua, &map, "wait_for", ctx, |_, ctx, (map_id, timeout): (Option<u32>, Option<f64>)| async move {
        let deadline = deadline(timeout)?;
        let from = ctx.map().await.ok().map(|map| map.id);
        loop {
            if let Ok(map) = ctx.map().await {
                let arrived = match map_id {
                    Some(wanted) => map.id == wanted,
                    None => Some(map.id) != from,
                };
                if arrived {
                    return Ok(true);
                }
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(false);
            }
            ctx.sleep(POLL).await;
        }
    })?;
    add(lua, &map, "arrive", ctx, |lua, ctx, options: Option<Table>| async move {
        let options: ArriveOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("map.arrive(): {e}")))?,
            None => ArriveOptions::default(),
        };
        if let Some(wanted) = options.id {
            let until = Instant::now() + seconds_option(options.timeout, ARRIVE_TIME);
            while !ctx.map().await.is_ok_and(|map| map.id == wanted) {
                if Instant::now() >= until {
                    return Ok(false);
                }
                ctx.sleep(POLL).await;
            }
        }
        // The server may bring the monsters of a map (a room of a time-space) a moment later.
        let until = Instant::now() + seconds_option(options.spawn, Duration::from_secs(u64::from(SPAWN_SECONDS)));
        while !ctx.entities().await?.iter().any(|entity| matches!(entity, Entity::Monster(_))) && Instant::now() < until {
            ctx.sleep(POLL).await;
        }
        Ok(true)
    })?;
    add(lua, &map, "is_walkable", ctx, |_, ctx, args: MultiValue| async move {
        let cell = Args::new(args).cell("map.is_walkable()")?;
        let map_id = ctx.map().await?.id;
        let grid = ctx.host.grid(&ctx.client_id, map_id).await;
        ctx.guard.waited();
        Ok(grid.map(|grid| grid.is_walkable(cell.x, cell.y)))
    })?;
    api.set("map", map)
}

/// The portals of the map, the nearest to the character first.
async fn sorted_portals(ctx: &Ctx) -> LuaResult<Vec<(f32, Portal)>> {
    let here = ctx.player().await?.position;
    let mut portals: Vec<(f32, Portal)> =
        ctx.map().await?.portals.into_iter().map(|portal| (distance(portal.position, here), portal)).collect();
    portals.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(portals)
}

fn portal_table(lua: &Lua, (far, portal): &(f32, Portal)) -> LuaResult<Value> {
    let value = to_lua(lua, portal)?;
    if let Value::Table(table) = &value {
        table.set("distance", f64::from(*far))?;
    }
    Ok(value)
}

async fn portal_list(lua: &Lua, ctx: &Ctx) -> LuaResult<Table> {
    let portals = sorted_portals(ctx).await?;
    lua.create_sequence_from(portals.iter().map(|portal| portal_table(lua, portal)).collect::<LuaResult<Vec<_>>>()?)
}

/// How long `use_portal`, `npc_run`, and `interact_object` wait for portals or NPCs to
/// finish streaming from the server right after a map transition (`c_map`).
const MAP_ENTITY_WAIT: Duration = Duration::from_secs(5);

/// Walks onto a portal and waits until the game has changed the map. The portal is the
/// one leading to a map id, the one at a cell, or the nearest.
async fn use_portal(ctx: &Ctx, target: Value) -> LuaResult<bool> {
    enum PortalQuery {
        Nearest,
        Cell(Position),
        MapId(u32),
    }
    let query = match &target {
        Value::Nil => PortalQuery::Nearest,
        Value::Table(table) => {
            let cell = cell_of(table).ok_or_else(|| runtime("map.use_portal(): this table is not a cell or a portal"))?;
            PortalQuery::Cell(cell)
        }
        value => {
            let map_id = number(value).ok_or_else(|| runtime("map.use_portal() takes a map id, a portal or a cell"))? as u32;
            PortalQuery::MapId(map_id)
        }
    };
    // Right after a map transition (`c_map`), `gp` portals can take a moment to stream from the server.
    let wait_until = Instant::now() + MAP_ENTITY_WAIT;
    let (portals, goal) = loop {
        let portals = sorted_portals(ctx).await?;
        let found = match query {
            PortalQuery::Nearest => portals.first().map(|(_, p)| p.position),
            PortalQuery::Cell(cell) => {
                portals.iter().min_by(|a, b| distance(a.1.position, cell).total_cmp(&distance(b.1.position, cell))).map(|(_, p)| p.position)
            }
            PortalQuery::MapId(map_id) => portals.iter().find(|(_, p)| p.target_map == Some(map_id)).map(|(_, p)| p.position),
        };
        if let Some(goal) = found {
            break (portals, goal);
        }
        match query {
            // Without a known portal at a cell, walk onto the cell itself right away.
            PortalQuery::Cell(cell) => break (portals, cell),
            PortalQuery::Nearest | PortalQuery::MapId(_) => {
                if Instant::now() >= wait_until {
                    return Ok(false);
                }
                ctx.sleep(POLL).await;
            }
        }
    };
    // The last portal of a time-space leads nowhere: the server ends the time-space there
    // with its score, which counts as getting through.
    let mut listener = ctx.packets.listen(ctx.host.clone());
    match walk_until(ctx, goal, 0.0, WALK_TIMEOUT).await? {
        Walked::MapChanged => return Ok(true),
        Walked::Failed => return Ok(scored(ctx, &mut listener)),
        Walked::Arrived => {}
    }
    let from = ctx.map().await?.id;
    let others: Vec<Position> = portals.iter().map(|(_, portal)| portal.position).filter(|position| *position != goal).collect();
    for attempt in 0..=PORTAL_STEPS_AGAIN {
        let started = Instant::now();
        while started.elapsed() < PORTAL_TIME {
            if scored(ctx, &mut listener) {
                return Ok(true);
            }
            ctx.sleep(POLL).await;
            if ctx.map().await.is_ok_and(|map| map.id != from) {
                return Ok(true);
            }
        }
        if attempt == PORTAL_STEPS_AGAIN {
            break;
        }
        // The game asks to go through a portal when a walk ends on it, and a portal may
        // not take the character yet (a time-space that is being started): walk off it and
        // back on, which asks again.
        let Some(off) = step_off(ctx, goal, &others).await? else { break };
        if off == Walked::MapChanged {
            return Ok(true);
        }
        match walk_until(ctx, goal, 0.0, WALK_TIMEOUT).await? {
            Walked::MapChanged => return Ok(true),
            Walked::Failed => return Ok(false),
            Walked::Arrived => {}
        }
    }
    Ok(scored(ctx, &mut listener))
}

/// Notes the score of a time-space among the packets that came (`score`, sent when the
/// character steps on the last portal; it ends the time-space). True if it came.
fn scored(ctx: &Ctx, listener: &mut super::PacketListener) -> bool {
    while let Some(packet) = listener.try_recv() {
        if packet.direction == PacketDirection::Received && packet.text.split(' ').next() == Some("score") {
            let shown: String = packet.text.chars().take(80).collect();
            ctx.log(LogLevel::Info, format!("The time-space ended here: the server sent '{shown}…'"));
            *ctx.score.lock().unwrap() = Some(packet.text);
            return true;
        }
    }
    false
}

/// Walks onto a cell next to `cell` that can be walked on and is not one of `avoid`;
/// `None` if there is none.
async fn step_off(ctx: &Ctx, cell: Position, avoid: &[Position]) -> LuaResult<Option<Walked>> {
    let grid = ctx.host.grid(&ctx.client_id, ctx.map().await?.id).await;
    ctx.guard.waited();
    const AROUND: [(i32, i32); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, -1), (1, -1), (-1, 1)];
    for (dx, dy) in AROUND {
        let (Ok(x), Ok(y)) = (u16::try_from(i32::from(cell.x) + dx), u16::try_from(i32::from(cell.y) + dy)) else { continue };
        let next = Position { x, y };
        if avoid.contains(&next) || grid.as_ref().is_some_and(|grid| !grid.is_walkable(x, y)) {
            continue;
        }
        match walk_until(ctx, next, 0.0, STEP_OFF_TIME).await? {
            Walked::Failed => continue,
            walked => return Ok(Some(walked)),
        }
    }
    Ok(None)
}

// ---- skills and fighting ---------------------------------------------------------------------

fn usable(skill: &Skill) -> bool {
    skill.castable && skill.cooldown.is_none() && skill.target.is_some_and(|target| target != SkillTarget::Cell)
}

async fn find_skill(ctx: &Ctx, value: &Value, what: &str) -> LuaResult<Option<Skill>> {
    let named = Named::from(value, what)?;
    let skills = ctx.skills().await?;
    Ok(named.find(&skills, |skill| skill.vnum, |skill| &skill.name).cloned())
}

/// Whom a skill is cast on: `nil` or `"self"` for the character (or the game's own
/// target), an entity, or the id of a monster.
fn cast_target(value: &Value) -> LuaResult<Option<EntityKey>> {
    match value {
        Value::Nil => Ok(None),
        Value::String(text) if text.to_str()?.as_ref() as &str == "self" => Ok(None),
        value => entity_key(value, EntityType::Monster, "skills.cast()").map(Some),
    }
}

async fn cast(ctx: &Ctx, skill: &Skill, target: Option<EntityKey>, select: bool) -> LuaResult<bool> {
    if !usable(skill) {
        return Ok(false);
    }
    let target = target.filter(|_| skill.target != Some(SkillTarget::Caster));
    let params = api::skills::UseParams { cast_id: skill.cast_id, target, select };
    Ok(ctx.act::<api::skills::Use>(params).await?.is_some())
}

fn install_skills(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let skills = lua.create_table()?;
    add(lua, &skills, "list", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.skills().await?) })?;
    add(lua, &skills, "get", ctx, |lua, ctx, skill: Value| async move {
        match find_skill(&ctx, &skill, "skills.get()").await? {
            Some(skill) => to_lua(&lua, &skill),
            None => Ok(Value::Nil),
        }
    })?;
    add(lua, &skills, "is_ready", ctx, |_, ctx, skill: Value| async move {
        Ok(find_skill(&ctx, &skill, "skills.is_ready()").await?.is_some_and(|skill| skill.castable && skill.cooldown.is_none()))
    })?;
    add(lua, &skills, "cooldown", ctx, |_, ctx, skill: Value| async move {
        let skill = find_skill(&ctx, &skill, "skills.cooldown()").await?;
        Ok(skill.and_then(|skill| skill.cooldown).map_or(0.0, |cooldown| f64::from(cooldown.remaining_ms) / 1000.0))
    })?;
    add(lua, &skills, "cast", ctx, |_, ctx, (skill, target): (Value, Value)| async move {
        let Some(skill) = find_skill(&ctx, &skill, "skills.cast()").await? else { return Ok(false) };
        let select = ctx.host.bot_config(&ctx.client_id).combat.select_target;
        cast(&ctx, &skill, cast_target(&target)?, select).await
    })?;
    api.set("skills", skills)?;

    add(lua, api, "attack", ctx, |_, ctx, target: Value| async move {
        let key = entity_key(&target, EntityType::Monster, "attack()")?;
        attack(&ctx, key).await
    })?;
    add(lua, api, "kill", ctx, |lua, ctx, (target, options): (Value, Option<Table>)| async move {
        let key = entity_key(&target, EntityType::Monster, "kill()")?;
        let timeout = timeout_option(&lua, options, "kill()")?.unwrap_or(KILL_TIMEOUT);
        kill(&ctx, key, timeout).await
    })?;
    add(lua, api, "kill_all", ctx, |lua, ctx, options: Option<Table>| async move {
        let options: AreaOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("kill_all(): {e}")))?,
            None => AreaOptions::default(),
        };
        kill_all(&ctx, options).await
    })?;
    add(lua, api, "pick_up_all", ctx, |lua, ctx, options: Option<Table>| async move {
        let options: AreaOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("pick_up_all(): {e}")))?,
            None => AreaOptions::default(),
        };
        pick_up_all(&ctx, options).await
    })?;
    Ok(())
}

fn timeout_option(lua: &Lua, options: Option<Table>, what: &str) -> LuaResult<Option<Duration>> {
    let Some(options) = options else { return Ok(None) };
    let options: WalkOptions = lua.from_value(Value::Table(options)).map_err(|e| runtime(format!("{what}: {e}")))?;
    Ok(options.timeout.map(seconds_of))
}

/// The skill the character attacks a monster with now: the first of the bot's skills
/// config that is ready and whose conditions hold, or else the first skill of the bar that
/// is ready and is cast on others.
async fn pick_skill(ctx: &Ctx, config: &BotConfig, target: &Monster) -> LuaResult<Option<Skill>> {
    let skills = ctx.skills().await?;
    let player = ctx.player().await?;
    if config.skills.iter().any(|rule| rule.caster.is_none()) {
        let entities = ctx.entities().await?;
        let monsters: Vec<&Monster> = entities
            .iter()
            .filter_map(|entity| match entity {
                Entity::Monster(monster) if may_attack(&config.combat, monster) => Some(monster),
                _ => None,
            })
            .collect();
        let companions: Vec<&Npc> = entities
            .iter()
            .filter_map(|entity| match entity {
                Entity::Npc(npc) if npc.owner_id == Some(player.id) && (npc.is_pet || npc.is_partner) => Some(npc),
                _ => None,
            })
            .collect();
        let tokens = ctx.link.token_state();
        for rule in config.skills.iter().filter(|rule| rule.enabled && rule.caster.is_none()) {
            let Some(skill) = skills.iter().find(|skill| skill.vnum == rule.vnum && usable(skill)) else { continue };
            let reach = f32::from(skill.range).max(MIN_REACH);
            let enemies_in_reach = monsters.iter().filter(|monster| distance(monster.position, player.position) <= reach).count();
            let situation = Situation {
                player: &player,
                companions: &companions,
                since_last_use: None,
                fight: Some(Fight { enemies_in_reach, target_hp: target.hp.percent }),
                tokens,
            };
            if situation.allows(&rule.conditions, rule.matching)
                && let Some(resolved) = resolve_token_skill(&rule.conditions, skill, &skills, tokens)
            {
                return Ok(Some(resolved.clone()));
            }
        }
        return Ok(None);
    }
    let on_others = |skill: &&Skill| usable(skill) && matches!(skill.target, Some(SkillTarget::Entity | SkillTarget::SelfOrEntity));
    Ok(skills.iter().find(on_others).cloned())
}

async fn monster(ctx: &Ctx, id: u32) -> LuaResult<Option<Monster>> {
    Ok(ctx.entities().await?.into_iter().find_map(|entity| match entity {
        Entity::Monster(monster) if monster.id == id && monster.hp.percent > 0 => Some(monster),
        _ => None,
    }))
}

/// Casts one skill on a monster. False if it is gone or no skill is ready.
async fn attack(ctx: &Ctx, key: EntityKey) -> LuaResult<bool> {
    let Some(target) = monster(ctx, key.id).await? else { return Ok(false) };
    let config = ctx.host.bot_config(&ctx.client_id);
    let Some(skill) = pick_skill(ctx, &config, &target).await? else { return Ok(false) };
    if config.combat.attack_with_companions {
        ctx.act::<api::companions::Attack>(key).await?;
    }
    cast(ctx, &skill, Some(key), config.combat.select_target).await
}

/// Attacks a monster until it is dead or gone. False if it was still there after `timeout`.
async fn kill(ctx: &Ctx, key: EntityKey, timeout: Duration) -> LuaResult<bool> {
    let started = Instant::now();
    loop {
        if monster(ctx, key.id).await?.is_none() {
            return Ok(true);
        }
        if started.elapsed() >= timeout {
            return Ok(false);
        }
        let cast = attack(ctx, key).await?;
        ctx.sleep(if cast { CAST_TIME } else { POLL }).await;
    }
}

/// Where `kill_all` and `pick_up_all` look.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AreaOptions {
    /// Cells around where the character is when it starts; the combat config's radius
    /// (8 for items) by default.
    radius: Option<f64>,
    /// Only these monsters (or items).
    vnum: OneOrMany,
    /// Seconds; no limit by default.
    timeout: Option<f64>,
    /// Items: also those dropped for somebody else.
    others: bool,
}

/// Fights the monsters around until none is left. Answers how many it killed.
/// When `options.radius` is explicitly `<= 0`, roams the whole map using A* pathfinding
/// (`walk_until`) to hunt matching monsters and picks up nearby quest drops after each kill.
async fn kill_all(ctx: &Ctx, options: AreaOptions) -> LuaResult<u32> {
    let config = ctx.host.bot_config(&ctx.client_id);
    let whole_map = options.radius.is_some_and(|r| r <= 0.0);
    let radius = if whole_map { f32::INFINITY } else { options.radius.unwrap_or_else(|| f64::from(config.combat.radius)) as f32 };
    let anchor = ctx.player().await?.position;
    let deadline = deadline(options.timeout)?;
    let listed = !matches!(options.vnum, OneOrMany::None);
    let mut unreachable: HashSet<u32> = HashSet::new();
    let (mut killed, mut clear_since) = (0, None::<Instant>);
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(killed);
        }
        let entities = ctx.entities().await?;
        let around: Vec<&Monster> = entities
            .iter()
            .filter_map(|entity| match entity {
                Entity::Monster(monster)
                    if monster.hp.percent > 0
                        && !unreachable.contains(&monster.id)
                        && (whole_map || distance(monster.position, anchor) <= radius)
                        && match listed {
                            true => options.vnum.admits(u32::from(monster.vnum)),
                            false => may_attack(&config.combat, monster),
                        } =>
                {
                    Some(monster)
                }
                _ => None,
            })
            .collect();
        let here = ctx.player().await?.position;
        let combat = CombatConfig { priority: config.combat.priority.clone(), ..CombatConfig::default() };
        let Some(target) = pick_target(&combat, &around, here) else {
            if clear_since.get_or_insert_with(Instant::now).elapsed() >= CLEAR_TIME {
                return Ok(killed);
            }
            ctx.sleep(POLL).await;
            continue;
        };
        clear_since = None;
        let (target_id, target_pos) = (target.id, target.position);
        if whole_map && distance(here, target_pos) > 4.0 {
            let walk_budget =
                deadline.map_or(Duration::from_secs(15), |d| d.saturating_duration_since(Instant::now()).min(Duration::from_secs(15)));
            match walk_until(ctx, target_pos, 2.5, walk_budget).await? {
                Walked::MapChanged => return Ok(killed),
                Walked::Failed => {
                    unreachable.insert(target_id);
                    continue;
                }
                Walked::Arrived => {}
            }
        }
        let key = EntityKey { kind: EntityType::Monster, id: target_id };
        let left = deadline.map_or(KILL_TIMEOUT, |deadline| deadline.saturating_duration_since(Instant::now()).min(KILL_TIMEOUT));
        if kill(ctx, key, left).await? {
            killed += 1;
            if whole_map {
                // Grab nearby quest drops right after each kill so hunt-and-collect desert quests don't leave drops behind.
                let me = ctx.player().await?.id;
                let now_pos = ctx.player().await?.position;
                let quest_drops: Vec<u32> = ctx
                    .entities()
                    .await?
                    .into_iter()
                    .filter_map(|e| match e {
                        Entity::Item(it)
                            if it.is_quest_item && it.owner_id.is_none_or(|o| o == me) && distance(now_pos, it.position) <= 6.0 =>
                        {
                            Some(it.id)
                        }
                        _ => None,
                    })
                    .collect();
                for drop_id in quest_drops {
                    let drop_until = Some(Instant::now() + Duration::from_secs(4));
                    let _ = pick_up(ctx, drop_id, drop_until).await?;
                }
            }
        }
    }
}

/// Picks up the items around that are the character's to take. Answers how many.
async fn pick_up_all(ctx: &Ctx, options: AreaOptions) -> LuaResult<u32> {
    let radius = options.radius.unwrap_or(8.0) as f32;
    let player = ctx.player().await?;
    let (anchor, me) = (player.position, player.id);
    let deadline = deadline(options.timeout)?;
    let mut unreachable = HashSet::new();
    let mut picked = 0;
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(picked);
        }
        let here = ctx.player().await?.position;
        let entities = ctx.entities().await?;
        let nearest = entities
            .iter()
            .filter_map(|entity| match entity {
                Entity::Item(item)
                    if options.vnum.admits(u32::from(item.vnum))
                        && (options.others || item.owner_id.is_none_or(|owner| owner == me))
                        && !unreachable.contains(&item.id)
                        && distance(item.position, anchor) <= radius =>
                {
                    Some(item)
                }
                _ => None,
            })
            .min_by(|a, b| distance(a.position, here).total_cmp(&distance(b.position, here)));
        let Some(item) = nearest else { return Ok(picked) };
        let id = item.id;
        match pick_up(ctx, id, deadline).await? {
            true => picked += 1,
            false => {
                unreachable.insert(id);
            }
        }
    }
}

// ---- the bags ----------------------------------------------------------------------------------

/// The items of the bags, each with the name of its bag.
async fn bag_items(ctx: &Ctx, bag: Option<&str>) -> LuaResult<Vec<(String, InventoryItem)>> {
    let bags = ctx.bags().await?;
    let mut items = Vec::new();
    for bag_of in bags {
        let name = serde_json::to_value(bag_of.bag_type).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default();
        if bag.is_none_or(|wanted| wanted == name) {
            items.extend(bag_of.items.into_iter().map(|item| (name.clone(), item)));
        }
    }
    Ok(items)
}

fn item_table(lua: &Lua, (bag, item): &(String, InventoryItem)) -> LuaResult<Value> {
    let value = to_lua(lua, item)?;
    if let Value::Table(table) = &value {
        table.set("bag", bag.as_str())?;
    }
    Ok(value)
}

/// The vnum of an item named by its vnum or by (a part of) its name among what the
/// character carries.
async fn item_vnum(ctx: &Ctx, value: &Value, what: &str) -> LuaResult<Option<u32>> {
    match Named::from(value, what)? {
        Named::Vnum(vnum) => Ok(Some(vnum)),
        named => {
            let items: Vec<InventoryItem> = bag_items(ctx, None).await?.into_iter().map(|(_, item)| item).collect();
            Ok(named.find(&items, |item| item.vnum, |item| &item.name).map(|item| item.vnum))
        }
    }
}

async fn count(ctx: &Ctx, value: &Value) -> LuaResult<u32> {
    let named = Named::from(value, "inventory.count()")?;
    let items = bag_items(ctx, None).await?;
    let by_name = items.iter().any(|(_, item)| named.matches(item.vnum, &item.name));
    // A part of a name counts when no item has that very name.
    let named = match (&named, by_name) {
        (Named::Name(part), false) => {
            let part = part.clone();
            return Ok(items
                .iter()
                .filter(|(_, item)| item.name.to_lowercase().contains(&part))
                .map(|(_, item)| u32::from(item.quantity))
                .sum());
        }
        _ => named,
    };
    Ok(items.iter().filter(|(_, item)| named.matches(item.vnum, &item.name)).map(|(_, item)| u32::from(item.quantity)).sum())
}

fn install_inventory(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let inventory = lua.create_table()?;
    add(lua, &inventory, "bags", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.bags().await?) })?;
    add(lua, &inventory, "items", ctx, |lua, ctx, bag: Option<String>| async move {
        let items = bag_items(&ctx, bag.as_deref()).await?;
        lua.create_sequence_from(items.iter().map(|item| item_table(&lua, item)).collect::<LuaResult<Vec<_>>>()?)
    })?;
    add(lua, &inventory, "find", ctx, |lua, ctx, item: Value| async move {
        let named = Named::from(&item, "inventory.find()")?;
        let items = bag_items(&ctx, None).await?;
        let found = match &named {
            Named::Vnum(vnum) => items.iter().find(|(_, item)| item.vnum == *vnum),
            Named::Name(name) => items
                .iter()
                .find(|(_, item)| item.name.to_lowercase() == *name)
                .or_else(|| items.iter().find(|(_, item)| item.name.to_lowercase().contains(name.as_str()))),
        };
        match found {
            Some(found) => item_table(&lua, found),
            None => Ok(Value::Nil),
        }
    })?;
    add(lua, &inventory, "count", ctx, |_, ctx, item: Value| async move { count(&ctx, &item).await })?;
    add(lua, &inventory, "has", ctx, |_, ctx, (item, at_least): (Value, Option<u32>)| async move {
        Ok(count(&ctx, &item).await? >= at_least.unwrap_or(1))
    })?;
    add(lua, &inventory, "free_slots", ctx, |_, ctx, bag: Option<String>| async move { free_slots(&ctx, bag).await })?;
    add(lua, &inventory, "is_full", ctx, |_, ctx, bag: Option<String>| async move {
        Ok(free_slots(&ctx, bag).await?.is_some_and(|free| free == 0))
    })?;
    add(lua, &inventory, "use", ctx, |_, ctx, item: Value| async move {
        let Some(vnum) = item_vnum(&ctx, &item, "inventory.use()").await? else { return Ok(false) };
        Ok(ctx.act::<api::inventory::Use>(api::inventory::UseParams { vnum }).await?.is_some())
    })?;
    add(lua, &inventory, "use_on", ctx, |_, ctx, (item, target): (Value, Value)| async move {
        let Some(vnum) = item_vnum(&ctx, &item, "inventory.use_on()").await? else { return Ok(false) };
        let target = entity_key(&target, EntityType::Player, "inventory.use_on()")?;
        Ok(ctx.act::<api::inventory::UseOn>(api::inventory::UseOnParams { vnum, target }).await?.is_some())
    })?;
    api.set("inventory", inventory)
}

/// Free slots of a bag (the main bag by default); `None` for bags the game does not limit.
async fn free_slots(ctx: &Ctx, bag: Option<String>) -> LuaResult<Option<u32>> {
    let wanted = bag.unwrap_or_else(|| "main".into());
    let bags = ctx.bags().await?;
    let found = bags.iter().find(|bag| {
        serde_json::to_value(bag.bag_type).ok().and_then(|v| v.as_str().map(str::to_owned)).as_deref() == Some(wanted.as_str())
    });
    let Some(bag) = found else { return Err(runtime(format!("'{wanted}' is not a bag: main, etc, equipment, specialists or costumes"))) };
    Ok(bag.slots.map(|slots| u32::from(slots).saturating_sub(bag.items.len() as u32)))
}

// ---- pets and partner ------------------------------------------------------------------------

fn companion_kind(kind: &str) -> LuaResult<CompanionKind> {
    match kind {
        "pet" => Ok(CompanionKind::Pet),
        "partner" => Ok(CompanionKind::Partner),
        other => Err(runtime(format!("'{other}' is not a companion: pet or partner"))),
    }
}

async fn companion_npcs(ctx: &Ctx) -> LuaResult<Vec<(f32, Entity)>> {
    let player = ctx.player().await?;
    Ok(ctx
        .entities()
        .await?
        .into_iter()
        .filter(|entity| matches!(entity, Entity::Npc(npc) if npc.owner_id == Some(player.id) && (npc.is_pet || npc.is_partner)))
        .map(|entity| (distance(entity.position(), player.position), entity))
        .collect())
}

fn install_companions(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let companions = lua.create_table()?;
    add(lua, &companions, "list", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.read::<api::companions::List>(()).await?) })?;
    add(lua, &companions, "npcs", ctx, |lua, ctx, ()| async move { entity_list(&lua, &companion_npcs(&ctx).await?) })?;
    add(lua, &companions, "hp", ctx, |_, ctx, kind: String| async move {
        let partner = companion_kind(&kind)? == CompanionKind::Partner;
        Ok(companion_npcs(&ctx).await?.into_iter().find_map(|(_, entity)| match entity {
            Entity::Npc(npc) if npc.is_partner == partner => Some(npc.hp.percent),
            _ => None,
        }))
    })?;
    add(lua, &companions, "attack", ctx, |_, ctx, target: Value| async move {
        let key = entity_key(&target, EntityType::Monster, "companions.attack()")?;
        Ok(ctx.act::<api::companions::Attack>(key).await?.unwrap_or(0))
    })?;
    add(lua, &companions, "walk_to", ctx, |_, ctx, args: MultiValue| async move {
        let goal = Args::new(args).cell("companions.walk_to()")?;
        Ok(ctx.act::<api::companions::Walk>(api::Cell { x: goal.x, y: goal.y }).await?.unwrap_or(0))
    })?;
    add(lua, &companions, "use_skill", ctx, |_, ctx, (kind, slot, target): (String, u8, Value)| async move {
        let target = match target {
            Value::Nil => None,
            target => Some(entity_key(&target, EntityType::Monster, "companions.use_skill()")?),
        };
        let select = ctx.host.bot_config(&ctx.client_id).combat.select_target;
        let params = api::companions::UseSkillParams { companion: companion_kind(&kind)?, slot, target, select };
        Ok(ctx.act::<api::companions::UseSkill>(params).await?.is_some())
    })?;
    api.set("companions", companions)
}

// ---- the bot -----------------------------------------------------------------------------------

fn install_bot(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let bot = lua.create_table()?;
    add_sync(lua, &bot, "is_running", ctx, |_, ctx, ()| Ok(ctx.host.bot_status(&ctx.client_id).running))?;
    add_sync(lua, &bot, "status", ctx, |_, ctx, ()| Ok(ctx.host.bot_status(&ctx.client_id).activity))?;
    add_sync(lua, &bot, "config", ctx, |lua, ctx, ()| to_lua(lua, &ctx.host.bot_config(&ctx.client_id)))?;
    add_sync(lua, &bot, "start", ctx, |_, ctx, ()| match ctx.host.start_bot(&ctx.client_id) {
        Ok(()) => Ok(true),
        Err(e) => {
            ctx.log(LogLevel::Warn, format!("the bot did not start: {e:#}"));
            Ok(false)
        }
    })?;
    add(lua, &bot, "stop", ctx, |_, ctx, ()| async move {
        let stopped = ctx.host.stop_bot(&ctx.client_id).await;
        ctx.guard.waited();
        stopped.map_err(|e| runtime(format!("{e:#}")))
    })?;
    for name in ["standby", "pause"] {
        add_sync(lua, &bot, name, ctx, |_, ctx, ()| {
            ctx.direct(|directive| *directive = Directive::help(BotHelp { items: true, fight: false, pick_up: false, route: false }))
        })?;
    }
    add_sync(lua, &bot, "follow_route", ctx, |_, ctx, ()| ctx.direct(|directive| directive.help.route = true))?;
    add_sync(lua, &bot, "help", ctx, |lua, ctx, options: Table| {
        let wanted: HelpOptions = lua.from_value(Value::Table(options)).map_err(|e| runtime(format!("bot.help(): {e}")))?;
        ctx.direct(|directive| {
            let help = &mut directive.help;
            help.items = wanted.items.unwrap_or(help.items);
            help.fight = wanted.fight.unwrap_or(help.fight);
            help.pick_up = wanted.pick_up.unwrap_or(help.pick_up);
            help.route = wanted.route.unwrap_or(help.route);
        })
    })?;
    add(lua, &bot, "fight", ctx, |lua, ctx, options: Option<Table>| async move {
        let options: FightOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("bot.fight(): {e}")))?,
            None => FightOptions::default(),
        };
        let radius = options.radius.map(|radius| radius.clamp(1.0, 255.0) as u8);
        let deadline = deadline(options.timeout)?;
        // Clear means clear for a while: monsters may spawn late, or in waves.
        let clear = seconds_of(options.clear.filter(|clear| clear.is_finite()).unwrap_or(f64::from(CLEAR_SECONDS)));
        ctx.direct(|directive| directive.fight = Some(radius))?;
        let mut clear_since: Option<Instant> = None;
        loop {
            ctx.sleep(POLL).await;
            let settled = ctx.host.bot_settled(&ctx.client_id);
            clear_since = if settled { clear_since.or_else(|| Some(Instant::now())) } else { None };
            let done = clear_since.is_some_and(|since| since.elapsed() >= clear);
            if done || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                // Back to what the bot helps with.
                ctx.direct(|directive| directive.fight = None)?;
                return Ok(settled);
            }
        }
    })?;
    add_sync(lua, &bot, "resume", ctx, |_, ctx, ()| {
        let holder = ctx.holder();
        ctx.host.release_bot(&ctx.client_id, &format!("{holder}:pause"));
        ctx.host.release_bot(&ctx.client_id, &holder);
        Ok(())
    })?;
    api.set("bot", bot)
}

/// What `bot.help()` switches; what it leaves out stays as it is.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HelpOptions {
    items: Option<bool>,
    fight: Option<bool>,
    pick_up: Option<bool>,
    route: Option<bool>,
}

/// How long `map.arrive()` waits for the character to be on its map by default.
const ARRIVE_TIME: Duration = Duration::from_secs(15);

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ArriveOptions {
    /// The map to be on; any by default.
    id: Option<u32>,
    /// Seconds to wait for that map; 15 by default.
    timeout: Option<f64>,
    /// Seconds to wait for the first monsters; 3 by default.
    spawn: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FightOptions {
    /// Cells around the character; the combat config's radius by default.
    radius: Option<f64>,
    /// Seconds; no limit by default.
    timeout: Option<f64>,
    /// Seconds nothing must be left for before the fight is over; 3 by default.
    clear: Option<f64>,
}

// ---- packets, login, friends -------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PacketWait {
    contains: Option<String>,
    timeout: Option<f64>,
    direction: Option<PacketDirection>,
}

fn install_packets(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let packets = lua.create_table()?;
    add(lua, &packets, "wait_for", ctx, |lua, ctx, (header, options): (String, Option<Table>)| async move {
        let options: PacketWait = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("packets.wait_for(): {e}")))?,
            None => PacketWait::default(),
        };
        let direction = options.direction.unwrap_or(PacketDirection::Received);
        let deadline = deadline(options.timeout)?;
        let mut packets = ctx.packets.listen(ctx.host.clone());
        loop {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let next = match left {
                Some(left) => tokio::time::timeout(left, packets.recv()).await,
                None => Ok(packets.recv().await),
            };
            ctx.guard.waited();
            let packet = match next {
                Err(_) => return Ok((Value::Nil, Value::Nil)),
                Ok(Ok(packet)) => packet,
                Ok(Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
            };
            let matches = packet.direction == direction
                && packet.text.split(' ').next() == Some(header.as_str())
                && options.contains.as_ref().is_none_or(|part| packet.text.contains(part.as_str()));
            if matches {
                let words = lua.create_sequence_from(packet.text.split(' ').map(str::to_owned))?;
                return Ok((Value::String(lua.create_string(&packet.text)?), Value::Table(words)));
            }
        }
    })?;
    for (name, direction) in [("send", PacketDirection::Sent), ("fake_receive", PacketDirection::Received)] {
        add(lua, &packets, name, ctx, move |_, ctx, text: String| async move {
            ctx.require(Permission::Packets)?;
            ensure_packet(&text)?;
            Ok(ctx.act::<api::packets::Inject>(api::packets::InjectParams { direction, text }).await?.is_some())
        })?;
    }
    api.set("packets", packets)
}

fn ensure_packet(text: &str) -> LuaResult<()> {
    match text.trim().is_empty() || text.contains(['\n', '\r', '\0']) {
        true => Err(runtime("a packet is one line of text")),
        false => Ok(()),
    }
}

fn install_login(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let login = lua.create_table()?;
    add(lua, &login, "screen", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.read::<api::login::Screen>(()).await?) })?;
    add(lua, &login, "servers", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.read::<api::login::Servers>(()).await?) })?;
    add(lua, &login, "characters", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.read::<api::login::Characters>(()).await?) })?;
    add(lua, &login, "select_server", ctx, |_, ctx, (server, channel): (u16, u16)| async move {
        ctx.require(Permission::Login)?;
        Ok(ctx.act::<api::login::SelectServer>(api::login::SelectServerParams { server, channel }).await?.is_some())
    })?;
    add(lua, &login, "select_character", ctx, |_, ctx, slot: u8| async move {
        ctx.require(Permission::Login)?;
        Ok(ctx.act::<api::login::SelectCharacter>(api::login::SelectCharacterParams { slot }).await?.is_some())
    })?;
    add(lua, &login, "logout", ctx, |_, ctx, ()| async move {
        ctx.require(Permission::Login)?;
        Ok(ctx.act::<api::login::Logout>(()).await?.is_some())
    })?;
    api.set("login", login)?;

    let friends = lua.create_table()?;
    add(lua, &friends, "list", ctx, |lua, ctx, ()| async move { to_lua(&lua, &ctx.read::<api::friends::List>(()).await?) })?;
    add(lua, &friends, "join_miniland", ctx, |_, ctx, id: u32| async move {
        Ok(ctx.act::<api::friends::JoinMiniland>(api::friends::JoinMinilandParams { id }).await?.is_some())
    })?;
    api.set("friends", friends)
}

// ---- NPC dialogs and time-spaces -----------------------------------------------------------------
//
// What the client does, as read from client 0.9.3.3261 (see docs/MACROS.md#time-spaces-and-npc-dialogs):
// a walk that ends on the stone of a time-space sends a bare `wreq`, which the server answers
// with `rbr …` (the window describing the time-space); its Enter button sends `wreq 1`. The
// offer to start comes as `dlgi #rstart^… …` (see timespace.rs). Levers are items on the
// ground, pulled by picking them up (`get`). The reward of a finished time-space is taken
// with `rsel`, and `escape` leaves it.

/// How long `timespace.enter()` waits for the window of the time-space by default.
const TIME_SPACE_WINDOW: Duration = Duration::from_secs(30);
/// When the window has not come this long after the character stood on the stone, it is
/// asked for again, as the client asks when a walk ends on the stone.
const TIME_SPACE_ASK_AGAIN: Duration = Duration::from_secs(3);
/// How long the game gets to move the character into or out of a time-space.
const TIME_SPACE_MOVE: Duration = Duration::from_secs(15);
/// The levers of time-spaces that are not pulled yet: "Pull Lever (Before)" and "Wooden
/// Lever (Before)" (they become 1045 and 1054 once pulled).
const LEVERS: [u16; 2] = [1000, 1053];
/// How long taking the reward waits for the score of the time-space.
const TIME_SPACE_SCORE: Duration = Duration::from_secs(10);
/// How often the same lever is tried before it is left alone.
const LEVER_TRIES: u32 = 2;
/// How long the character stands before a lever is clicked: the game cancels the lever's
/// bar if the character is still moving.
const LEVER_SETTLE: Duration = Duration::from_millis(600);
/// How long the server gets to answer the click on a lever with its bar (`delay`).
const LEVER_ANSWER: Duration = Duration::from_secs(3);
/// How long past the end of the bar the game gets to send the bar's command.
const LEVER_GRACE: Duration = Duration::from_secs(2);

/// Pulls a lever the character stands by, as a click on it does (client 0.9.3.3261): the
/// game sends `get 1 <character id> <lever id>`; the server answers `delay <ms> <type>
/// <command>` (as `delay 2000 1 #git^3379527`); the game shows a bar for that long (the
/// character "dances"), sending `guri 5 1 <character id> <percent> <type>` every second,
/// then `guri 5 1 <character id> 100 <type>` and the command. If the character does
/// anything but stand meanwhile, it cancels the bar with `guri 5 1 <character id> -1
/// <type>`.
///
/// The click is sent as a packet: the game's own pick-up (`player.pickUp`) does nothing
/// when called from outside the game's code. The bar is left to the game; only if it does
/// not finish it is it finished as the game would. True if the command was sent.
async fn pull_lever(ctx: &Ctx, lever: u32) -> LuaResult<bool> {
    ctx.sleep(LEVER_SETTLE).await;
    let me = ctx.player().await?.id;
    let mut listener = ctx.packets.listen(ctx.host.clone());
    let get = format!("get 1 {me} {lever}");
    if !send(ctx, &get).await? {
        ctx.log(LogLevel::Warn, format!("Lever {lever}: the game could not send '{get}'"));
        return Ok(false);
    }
    let Some(delay) = next_received(ctx, &mut listener, "delay", Instant::now() + LEVER_ANSWER).await? else {
        ctx.log(
            LogLevel::Warn,
            format!(
                "Lever {lever}: sent '{get}', but the server did not answer with its bar ('delay') within {} s",
                LEVER_ANSWER.as_secs()
            ),
        );
        return Ok(false);
    };
    let Some(ProgressBar { ms, kind, command }) = progress_bar(&delay) else {
        ctx.log(LogLevel::Warn, format!("Lever {lever}: cannot read the server's '{delay}'"));
        return Ok(false);
    };
    ctx.log(
        LogLevel::Info,
        format!(
            "Lever {lever}: sent '{get}'; the server answered '{delay}', standing still for {:.1} s while the game fills the bar",
            f64::from(ms) / 1000.0
        ),
    );
    let wait = Duration::from_millis(u64::from(ms)) + LEVER_GRACE;
    match bar_end(ctx, &mut listener, &command, Instant::now() + wait).await? {
        BarEnd::Done => {
            ctx.log(LogLevel::Info, format!("Lever {lever}: pulled, the game sent '{command}'"));
            Ok(true)
        }
        BarEnd::Cancelled(cancel) => {
            ctx.log(LogLevel::Warn, format!("Lever {lever}: the game cancelled the bar ('{cancel}'): the character moved or was busy"));
            Ok(false)
        }
        BarEnd::TimedOut(progress) => {
            let progress = if progress.is_empty() { "nothing of it".to_owned() } else { progress.join(", ") };
            let full = format!("guri 5 1 {me} 100 {kind}");
            let sent = send(ctx, &full).await? && send(ctx, &command).await?;
            match sent {
                true => ctx.log(
                    LogLevel::Info,
                    format!("Lever {lever}: the game did not finish the bar within {:.1} s (it sent {progress}), so NosVibeBOT did as the game does: sent '{full}' and '{command}'", wait.as_secs_f64()),
                ),
                false => ctx.log(LogLevel::Warn, format!("Lever {lever}: the game did not finish the bar (it sent {progress}), and could not be made to")),
            }
            Ok(sent)
        }
    }
}

/// The server's `delay <ms> <type> <command>`: a bar the game fills for `ms`, then sends
/// `command`.
struct ProgressBar {
    ms: u32,
    kind: String,
    command: String,
}

fn progress_bar(text: &str) -> Option<ProgressBar> {
    match text.split(' ').collect::<Vec<_>>().as_slice() {
        ["delay", ms, kind, command, ..] if !command.is_empty() => {
            Some(ProgressBar { ms: ms.parse().ok()?, kind: (*kind).to_owned(), command: (*command).to_owned() })
        }
        _ => None,
    }
}

/// How the bar of a lever ended.
enum BarEnd {
    /// The game sent the bar's command.
    Done,
    /// The game cancelled it with this.
    Cancelled(String),
    /// Neither came in time; what the game sent of the bar until then.
    TimedOut(Vec<String>),
}

/// Watches the game fill a bar, until it sends `command`, cancels the bar, or `until`.
async fn bar_end(ctx: &Ctx, listener: &mut super::PacketListener, command: &str, until: Instant) -> LuaResult<BarEnd> {
    let mut progress = Vec::new();
    loop {
        let next = tokio::time::timeout(until.saturating_duration_since(Instant::now()), listener.recv()).await;
        ctx.guard.waited();
        let packet = match next {
            Err(_) => return Ok(BarEnd::TimedOut(progress)),
            Ok(Ok(packet)) if packet.direction == PacketDirection::Sent => packet,
            Ok(Ok(_) | Err(RecvError::Lagged(_))) => continue,
            Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
        };
        if packet.text == command {
            return Ok(BarEnd::Done);
        }
        // guri 5 <entity type> <entity id> <percent, or -1 when cancelled> <type>
        if let ["guri", "5", _, _, percent, ..] = packet.text.split(' ').collect::<Vec<_>>().as_slice() {
            if *percent == "-1" {
                return Ok(BarEnd::Cancelled(packet.text));
            }
            progress.push(format!("{percent}%"));
        }
    }
}

/// Sends a packet to the server; false if the game could not.
async fn send(ctx: &Ctx, text: &str) -> LuaResult<bool> {
    Ok(ctx
        .act::<api::packets::Inject>(api::packets::InjectParams { direction: PacketDirection::Sent, text: text.to_owned() })
        .await?
        .is_some())
}

/// The text of the next packet from the server with this header, until `until`; `None`
/// when the time is up.
async fn next_received(ctx: &Ctx, listener: &mut super::PacketListener, header: &str, until: Instant) -> LuaResult<Option<String>> {
    loop {
        let next = tokio::time::timeout(until.saturating_duration_since(Instant::now()), listener.recv()).await;
        ctx.guard.waited();
        let packet = match next {
            Err(_) => return Ok(None),
            Ok(Ok(packet)) => packet,
            Ok(Err(RecvError::Lagged(_))) => continue,
            Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
        };
        if packet.direction == PacketDirection::Received && packet.text.split(' ').next() == Some(header) {
            return Ok(Some(packet.text));
        }
    }
}

/// Waits until the character is on another map than `from`, at most `time`.
async fn map_change(ctx: &Ctx, from: u32, time: Duration) -> LuaResult<bool> {
    let until = Instant::now() + time;
    loop {
        if ctx.map().await.is_ok_and(|map| map.id != from) {
            return Ok(true);
        }
        if Instant::now() >= until {
            return Ok(false);
        }
        ctx.sleep(POLL).await;
    }
}

/// Has the run answer the offer to start a time-space from now on (anew, when `fresh`),
/// and answers whether it was started; with `wait`, waits that long for it.
async fn start_time_space(ctx: &Ctx, fresh: bool, wait: Option<Duration>) -> LuaResult<bool> {
    let current = ctx.starter.lock().unwrap().as_ref().filter(|_| !fresh).map(Starter::started);
    let mut started = match current {
        Some(started) => started,
        None => {
            let (run_id, name) = match &ctx.run {
                Some(run) => (run.run_id.clone(), run.name.clone()),
                None => (String::new(), "Triggers".into()),
            };
            let starter = Starter::arm(&ctx.packets, ctx.host.clone(), ctx.link.clone(), ctx.client.clone(), run_id, name)
                .await
                .map_err(|e| runtime(format!("cannot watch for the offer to start: {e:#}")))?;
            let started = starter.started();
            *ctx.starter.lock().unwrap() = Some(starter);
            started
        }
    };
    if *started.borrow() {
        return Ok(true);
    }
    let Some(wait) = wait.filter(|wait| !wait.is_zero()) else { return Ok(false) };
    let result = tokio::time::timeout(wait, started.wait_for(|started| *started)).await;
    ctx.guard.waited();
    Ok(matches!(result, Ok(Ok(_))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ClearTimeSpaceOptions {
    stone: Option<CellArg>,
    mode: Option<String>,
    required_item: Option<u32>,
    required_count: Option<u32>,
    timeout: Option<f64>,
}

fn parse_rsfn(text: &str) -> Option<(i32, i32, i32)> {
    let mut parts = text.split_whitespace();
    if parts.next()? != "rsfn" {
        return None;
    }
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn parse_rsfp(text: &str) -> Option<(i32, i32)> {
    let mut parts = text.split_whitespace();
    if parts.next()? != "rsfp" {
        return None;
    }
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Infers which wall `(dx, dy)` of a Time-Space room a portal sits on (`(0,-1)` North, `(0,1)` South, `(-1,0)` West, `(1,0)` East).
fn portal_wall_dir(pos: Position, width: u16, height: u16) -> (i32, i32) {
    let top = pos.y;
    let bottom = height.saturating_sub(1).saturating_sub(pos.y);
    let left = pos.x;
    let right = width.saturating_sub(1).saturating_sub(pos.x);
    let min = top.min(bottom).min(left).min(right);
    if min == top {
        (0, -1)
    } else if min == bottom {
        (0, 1)
    } else if min == left {
        (-1, 0)
    } else {
        (1, 0)
    }
}

/// Shortest step `(dx, dy)` from `start` toward any unvisited room in `rooms` via BFS.
fn next_dir_to_unvisited(
    start: (i32, i32),
    rooms: &std::collections::HashMap<(i32, i32), i32>,
    visited: &HashSet<(i32, i32)>,
) -> Option<(i32, i32)> {
    use std::collections::VecDeque;
    let mut queue = VecDeque::new();
    let mut seen = HashSet::from([start]);
    for dir in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
        let nb = (start.0 + dir.0, start.1 + dir.1);
        if rooms.contains_key(&nb) && seen.insert(nb) {
            queue.push_back((nb, dir));
        }
    }
    while let Some((cur, first_dir)) = queue.pop_front() {
        if !visited.contains(&cur) {
            return Some(first_dir);
        }
        for dir in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
            let nb = (cur.0 + dir.0, cur.1 + dir.1);
            if rooms.contains_key(&nb) && seen.insert(nb) {
                queue.push_back((nb, first_dir));
            }
        }
    }
    None
}

async fn pull_levers_in_room(ctx: &Ctx) -> LuaResult<u32> {
    let map = ctx.map().await?.id;
    let mut tries: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    let mut pulled = 0;
    loop {
        let here = ctx.player().await?.position;
        let lever = ctx
            .entities()
            .await?
            .into_iter()
            .filter_map(|entity| match entity {
                Entity::Item(item) if LEVERS.contains(&item.vnum) => Some(item),
                _ => None,
            })
            .filter(|item| tries.get(&item.id).copied().unwrap_or(0) < LEVER_TRIES)
            .map(|item| (distance(here, item.position), item))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, lever)) = lever else { break };
        *tries.entry(lever.id).or_default() += 1;
        if walk_until(ctx, lever.position, 1.0, WALK_TIMEOUT).await? == Walked::MapChanged {
            break;
        }
        if pull_lever(ctx, lever.id).await? {
            pulled += 1;
            tries.insert(lever.id, LEVER_TRIES);
        }
        if ctx.map().await?.id != map {
            break;
        }
    }
    Ok(pulled)
}

/// RAII guard that temporarily disables any monster whitelist/ignore-bosses filter while inside
/// a Time-Space so the character clears all hostile TS rooms even if its farming Combat config
/// targets monsters from another map.
struct TsCombatGuard {
    ctx: Arc<Ctx>,
}

impl TsCombatGuard {
    fn enter(ctx: &Arc<Ctx>) -> Self {
        let mut ts_cfg = ctx.host.bot_config(&ctx.client_id);
        ts_cfg.combat.filter = nosvibebot_configs::bot::MonsterFilter::Blacklist;
        ts_cfg.combat.monsters.clear();
        ts_cfg.combat.ignore_bosses = false;
        ts_cfg.combat.radius = ts_cfg.combat.radius.max(32);
        ts_cfg.combat.stay_at_start = false;
        *ctx.ts_combat_override.lock().unwrap() = Some(ts_cfg.clone());
        ctx.host.override_bot(&ctx.client_id, Some(ts_cfg));
        Self { ctx: ctx.clone() }
    }
}

impl Drop for TsCombatGuard {
    fn drop(&mut self) {
        *self.ctx.ts_combat_override.lock().unwrap() = None;
        let restored = self.ctx.run.as_ref().and_then(|r| r.bot_configs.get(&self.ctx.client_id).cloned());
        self.ctx.host.override_bot(&self.ctx.client_id, restored);
    }
}

async fn has_living_ts_monsters(ctx: &Ctx) -> LuaResult<bool> {
    Ok(ctx.entities().await?.iter().any(|e| matches!(e, Entity::Monster(m) if m.hp.percent > 0)))
}

async fn fight_burst(ctx: &Ctx, clear_secs: f64, max_secs: f64) -> LuaResult<bool> {
    let until = Instant::now() + seconds_of(max_secs);
    let clear = seconds_of(clear_secs);
    ctx.direct(|directive| directive.fight = Some(Some(32)))?;
    let mut clear_since: Option<Instant> = None;
    loop {
        ctx.sleep(POLL).await;
        let settled = ctx.host.bot_settled(&ctx.client_id);
        clear_since = if settled { clear_since.or_else(|| Some(Instant::now())) } else { None };
        let done = clear_since.is_some_and(|since| since.elapsed() >= clear);
        if done || Instant::now() >= until {
            ctx.direct(|directive| directive.fight = None)?;
            return Ok(settled);
        }
    }
}

async fn inventory_vnum_count(ctx: &Ctx, vnum: u32) -> LuaResult<u32> {
    let items = bag_items(ctx, None).await?;
    Ok(items.into_iter().filter(|(_, item)| item.vnum == vnum).map(|(_, item)| u32::from(item.quantity)).sum())
}

/// Picks up required Time-Space quest items (plus any drops wanted by the bot's Drops config)
/// across the whole current room using A* walking + `get 1 <me> <id>`, skipping TS levers.
async fn loot_ts_room(ctx: &Ctx, req_item: Option<u32>, deadline: Instant) -> LuaResult<u32> {
    const TS_MAP_OBJECTS: [u16; 4] = [1000, 1045, 1053, 1054];
    let map = ctx.map().await?.id;
    let me = ctx.player().await?.id;
    let drops = ctx.host.bot_config(&ctx.client_id).drops;
    let mut unreachable = HashSet::new();
    let mut picked = 0u32;

    // Brief pause so `drop` packets from the last dead monster have arrived.
    ctx.sleep(Duration::from_millis(350)).await;

    while Instant::now() < deadline {
        if ctx.map().await.is_ok_and(|m| m.id != map) {
            break;
        }
        let here = ctx.player().await?.position;
        let entities = ctx.entities().await?;

        // Priority 1: required_item or quest drops anywhere in the room.
        // Priority 2: drops wanted by the bot's Drops config (within generous room radius).
        let candidate = entities
            .iter()
            .filter_map(|e| match e {
                Entity::Item(it) if !TS_MAP_OBJECTS.contains(&it.vnum) && !unreachable.contains(&it.id) => Some(it),
                _ => None,
            })
            .filter(|it| {
                let owner_ok = it.owner_id.is_none_or(|o| o == me) || drops.as_ref().is_some_and(|d| d.others);
                if !owner_ok {
                    return false;
                }
                let is_required = req_item.is_some_and(|v| u32::from(it.vnum) == v) || it.is_quest_item;
                if is_required {
                    return true;
                }
                drops.as_ref().is_some_and(|d| d.wants(u32::from(it.vnum)) && distance(here, it.position) <= f32::from(d.radius.max(24)))
            })
            .min_by(|a, b| {
                let a_req = req_item.is_some_and(|v| u32::from(a.vnum) == v) || a.is_quest_item;
                let b_req = req_item.is_some_and(|v| u32::from(b.vnum) == v) || b.is_quest_item;
                b_req.cmp(&a_req).then_with(|| distance(here, a.position).total_cmp(&distance(here, b.position)))
            });

        let Some(item) = candidate else {
            break;
        };
        let (id, vnum, name) = (item.id, item.vnum, item.name.clone());
        let item_deadline = (Instant::now() + Duration::from_secs(12)).min(deadline);
        if pick_up(ctx, id, Some(item_deadline)).await? {
            picked += 1;
            ctx.log(LogLevel::Info, format!("TS loot: picked up {name} (#{vnum})"));
        } else {
            unreachable.insert(id);
        }
    }
    Ok(picked)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EnterOptions {
    stone: Option<CellArg>,
    start: Option<bool>,
    timeout: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LeverOptions {
    radius: Option<f64>,
    vnum: OneOrMany,
}

fn seconds_option(value: Option<f64>, otherwise: Duration) -> Duration {
    value.map_or(otherwise, |seconds| if seconds.is_finite() { seconds_of(seconds) } else { Duration::ZERO })
}

fn format_npc_run_packet(command: &str, npc_id: u32) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("{id}") { Some(trimmed.replace("{id}", &npc_id.to_string())) } else { Some(format!("{trimmed} 2 {npc_id}")) }
}

/// Extracts the "Yes" or "No" response packet from a server prompt (`dlgi`, `dlg`, `qna`, `qnamli`, or `rp`).
/// Returns `Some("")` when "No" declines a prompt that has no explicit cancel packet.
fn extract_prompt_answer(packet: &str, yes: bool) -> Option<&str> {
    let words: Vec<&str> = packet.split_whitespace().collect();
    match words.as_slice() {
        ["dlgi" | "dlg", yes_cmd, no_cmd, ..] => {
            if yes {
                (!yes_cmd.is_empty()).then_some(*yes_cmd)
            } else if matches!(*no_cmd, "" | "0" | "-1" | "none") {
                Some("")
            } else {
                Some(*no_cmd)
            }
        }
        ["dlgi" | "dlg", yes_cmd] => {
            if yes {
                (!yes_cmd.is_empty()).then_some(*yes_cmd)
            } else {
                Some("")
            }
        }
        ["rp", _map, _x, _y, yes_cmd, ..] if !yes_cmd.is_empty() => Some(if yes { *yes_cmd } else { "" }),
        ["qna", yes_cmd, ..] if !yes_cmd.is_empty() => Some(if yes { *yes_cmd } else { "" }),
        ["qnamli" | "qnaml", _idx, yes_cmd, ..] if !yes_cmd.is_empty() => Some(if yes { *yes_cmd } else { "" }),
        _ => None,
    }
}

#[derive(Default, Deserialize)]
struct AnswerPromptOptions {
    #[serde(default)]
    choice: Option<String>,
    #[serde(default)]
    contains: Option<String>,
    #[serde(default)]
    timeout: Option<f64>,
}

#[derive(Default, Deserialize)]
struct InteractObjectOptions {
    vnum: u32,
    #[serde(default)]
    radius: Option<f64>,
}

#[derive(Default, Deserialize)]
struct NpcQuestsOptions {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    max_quests: Option<u8>,
}

/// Parses an incoming `npc_req 2 <npc_id> <dialog_id>` packet matching `npc_id`.
fn parse_npc_req_dialog(text: &str, npc_id: u32) -> Option<u32> {
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        ["npc_req", "2", id, dialog, ..] if id.parse::<u32>().ok() == Some(npc_id) => dialog.parse().ok(),
        _ => None,
    }
}

/// Drains incoming server packets for up to `wait`, auto-confirming any Yes/No quest prompt
/// (`dlgi` / `dlg` / `qna` / `qnamli`) and reporting whether a `qstlist` / `qsti` / `qr` arrived.
async fn drain_quest_reply(ctx: &Ctx, listener: &mut super::PacketListener, wait: Duration) -> LuaResult<bool> {
    let until = Instant::now() + wait;
    let mut saw_quest_update = false;
    loop {
        let rem = until.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(saw_quest_update);
        }
        let next = tokio::time::timeout(rem, listener.recv()).await;
        ctx.guard.waited();
        match next {
            Err(_) => return Ok(saw_quest_update),
            Ok(Ok(pkt)) if pkt.direction == PacketDirection::Received && !pkt.injected => {
                let header = pkt.text.split_whitespace().next().unwrap_or("");
                if matches!(header, "qstlist" | "qsti" | "qr") {
                    saw_quest_update = true;
                } else if let Some(ans) = extract_prompt_answer(&pkt.text, true)
                    && !ans.is_empty()
                {
                    let _ = send(ctx, ans).await?;
                }
            }
            Ok(Ok(_) | Err(RecvError::Lagged(_))) => continue,
            Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
        }
    }
}

async fn interact_progress(ctx: &Ctx, label: &str, trigger_packets: &[String]) -> LuaResult<bool> {
    ctx.sleep(LEVER_SETTLE).await;
    let me = ctx.player().await?.id;
    let mut listener = ctx.packets.listen(ctx.host.clone());
    for pkt in trigger_packets {
        if !send(ctx, pkt).await? {
            ctx.log(LogLevel::Warn, format!("{label}: could not send '{pkt}'"));
            return Ok(false);
        }
    }
    let Some(delay) = next_received(ctx, &mut listener, "delay", Instant::now() + LEVER_ANSWER).await? else {
        // Some quest objects finish immediately without a `delay` progress bar.
        return Ok(true);
    };
    let Some(ProgressBar { ms, kind, command }) = progress_bar(&delay) else {
        return Ok(false);
    };
    let wait = Duration::from_millis(u64::from(ms)) + LEVER_GRACE;
    match bar_end(ctx, &mut listener, &command, Instant::now() + wait).await? {
        BarEnd::Done => Ok(true),
        BarEnd::Cancelled(_) => Ok(false),
        BarEnd::TimedOut(_) => {
            let full = format!("guri 5 1 {me} 100 {kind}");
            Ok(send(ctx, &full).await? && send(ctx, &command).await?)
        }
    }
}

fn install_dialogs(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let dialogs = lua.create_table()?;
    add(lua, &dialogs, "skip", ctx, |_, ctx, on: Option<bool>| async move {
        ctx.require(Permission::Packets)?;
        if !on.unwrap_or(true) {
            ctx.dialogs.lock().unwrap().take();
            return Ok(());
        }
        if ctx.dialogs.lock().unwrap().is_none() {
            let (run_id, name) = match &ctx.run {
                Some(run) => (run.run_id.clone(), run.name.clone()),
                None => (String::new(), "Triggers".into()),
            };
            let skip = ctx
                .packets
                .skip_dialogs(ctx.host.clone(), ctx.client.clone(), run_id, name)
                .await
                .map_err(|e| runtime(format!("dialogs.skip(): {e:#}")))?;
            *ctx.dialogs.lock().unwrap() = Some(skip);
        }
        Ok(())
    })?;
    add_sync(lua, &dialogs, "is_skipping", ctx, |_, ctx, ()| Ok(ctx.dialogs.lock().unwrap().is_some()))?;
    add(lua, &dialogs, "npc_run", ctx, |_, ctx, (npc_vnum, command): (u32, String)| async move {
        ctx.require(Permission::Packets)?;
        let wait_until = Instant::now() + MAP_ENTITY_WAIT;
        let found = loop {
            let here = ctx.player().await?.position;
            let best = ctx
                .entities()
                .await?
                .into_iter()
                .filter_map(|e| match e {
                    Entity::Npc(n) if u32::from(n.vnum) == npc_vnum => Some((distance(here, n.position), n)),
                    _ => None,
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, n)| n);
            if best.is_some() || Instant::now() >= wait_until {
                break best;
            }
            ctx.sleep(POLL).await;
        };
        let Some(npc) = found else {
            ctx.log(LogLevel::Warn, format!("dialogs.npc_run(): no NPC with vnum {npc_vnum} on this map"));
            return Ok(false);
        };
        let here = ctx.player().await?.position;
        if distance(here, npc.position) > 3.0 && walk_until(&ctx, npc.position, 2.0, WALK_TIMEOUT).await? == Walked::MapChanged {
            return Ok(false);
        }
        let Some(packet) = format_npc_run_packet(&command, npc.id) else {
            return Ok(false);
        };
        let _ = send(&ctx, &format!("ncif 2 {}", npc.id)).await?;
        ctx.sleep(Duration::from_millis(120)).await;
        let ok = send(&ctx, &packet).await?;
        if ok {
            ctx.log(LogLevel::Info, format!("Sent NPC action '{packet}' to {} (#{npc_vnum})", npc.name));
        }
        Ok(ok)
    })?;
    add(lua, &dialogs, "npc_quests", ctx, |lua, ctx, (npc_vnum, options): (u32, Option<Table>)| async move {
        ctx.require(Permission::Packets)?;
        ctx.ensure_quest_capture();
        let opts: NpcQuestsOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("dialogs.npc_quests(): {e}")))?,
            None => NpcQuestsOptions::default(),
        };
        let mode = opts.mode.as_deref().unwrap_or("both");
        let do_turn_in = !mode.eq_ignore_ascii_case("accept_only");
        let do_accept = !mode.eq_ignore_ascii_case("turn_in_only");
        let max_quests = usize::from(opts.max_quests.unwrap_or(5).max(1));

        let wait_until = Instant::now() + MAP_ENTITY_WAIT;
        let found = loop {
            let here = ctx.player().await?.position;
            let best = ctx
                .entities()
                .await?
                .into_iter()
                .filter_map(|e| match e {
                    Entity::Npc(n) if u32::from(n.vnum) == npc_vnum => Some((distance(here, n.position), n)),
                    _ => None,
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, n)| n);
            if best.is_some() || Instant::now() >= wait_until {
                break best;
            }
            ctx.sleep(POLL).await;
        };
        let Some(npc) = found else {
            ctx.log(LogLevel::Warn, format!("dialogs.npc_quests(): no NPC with vnum {npc_vnum} on this map"));
            return Ok(false);
        };
        let here = ctx.player().await?.position;
        if distance(here, npc.position) > 3.0 && walk_until(&ctx, npc.position, 2.5, WALK_TIMEOUT).await? == Walked::MapChanged {
            return Ok(false);
        }

        let mut listener = ctx.packets.listen(ctx.host.clone());
        let _ = send(&ctx, &format!("ncif 2 {}", npc.id)).await?;
        ctx.sleep(Duration::from_millis(100)).await;
        let _ = send(&ctx, &format!("npc_req 2 {}", npc.id)).await?;

        // Wait for `npc_req 2 <npc_id> <dialog_id>` (accepting both raw and re-injected packets
        // so this works seamlessly whether `dialogs.skip(true)` is active or not).
        let dialog_until = Instant::now() + Duration::from_millis(2500);
        let mut dialog_id = None;
        loop {
            let rem = dialog_until.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let next = tokio::time::timeout(rem, listener.recv()).await;
            ctx.guard.waited();
            match next {
                Err(_) => break,
                Ok(Ok(pkt)) if pkt.direction == PacketDirection::Received => {
                    if let Some(id) = parse_npc_req_dialog(&pkt.text, npc.id) {
                        dialog_id = Some(id);
                        break;
                    }
                }
                Ok(Ok(_) | Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
            }
        }
        let Some(dialog_id) = dialog_id else {
            ctx.log(LogLevel::Warn, format!("dialogs.npc_quests(): {} (#{npc_vnum}) did not reply with an npc_req dialog", npc.name));
            return Ok(false);
        };

        let (accept_ids, turnin_ids) = ctx.host.dialog_quest_actions(&ctx.client_id, dialog_id).await;
        ctx.guard.waited();

        let mut turned_in = 0u32;
        let mut accepted = 0u32;

        if do_turn_in {
            // Claim any already-completed quest rewards first so slots free up before turn-ins.
            let ready_slots: Vec<u32> = ctx.packets.quests.lock().unwrap().claimable_slots(0).into_iter().map(|(s, _)| s).collect();
            for slot in ready_slots {
                if send(&ctx, &format!("qt 4 {slot}")).await? {
                    let _ = drain_quest_reply(&ctx, &mut listener, Duration::from_millis(260)).await?;
                }
            }

            let seen_list = ctx.packets.quests.lock().unwrap().has_seen_list();
            for &qid in &turnin_ids {
                if seen_list && !ctx.packets.quests.lock().unwrap().has(qid) {
                    continue;
                }
                let pkt = format!("n_run 200 {qid} 2 {}", npc.id);
                if send(&ctx, &pkt).await? {
                    if drain_quest_reply(&ctx, &mut listener, Duration::from_millis(260)).await? {
                        turned_in += 1;
                    }
                    let claimable: Vec<u32> = ctx.packets.quests.lock().unwrap().claimable_slots(0).into_iter().map(|(s, _)| s).collect();
                    for slot in claimable {
                        if send(&ctx, &format!("qt 4 {slot}")).await? {
                            let _ = drain_quest_reply(&ctx, &mut listener, Duration::from_millis(260)).await?;
                        }
                    }
                }
            }
        }

        if do_accept {
            for &qid in &accept_ids {
                let (sec_count, already_have, already_done) = {
                    let q = ctx.packets.quests.lock().unwrap();
                    (q.secondary_count(), q.has(qid), q.is_completed(qid))
                };
                if sec_count >= max_quests {
                    break;
                }
                if already_have || already_done {
                    continue;
                }
                let pkt = format!("n_run 3006 {qid} 2 {}", npc.id);
                if send(&ctx, &pkt).await? {
                    let _ = drain_quest_reply(&ctx, &mut listener, Duration::from_millis(260)).await?;
                    if ctx.packets.quests.lock().unwrap().has(qid) {
                        accepted += 1;
                    }
                }
            }
        }

        let (total_active, sec_active) = {
            let q = ctx.packets.quests.lock().unwrap();
            (q.active_count(), q.secondary_count())
        };
        ctx.log(
            LogLevel::Info,
            format!(
                "NPC {} (#{npc_vnum}, dialog {dialog_id}): turned in {turned_in}, accepted {accepted} (active: {total_active}, side: {sec_active}/{max_quests})",
                npc.name
            ),
        );
        Ok(true)
    })?;
    add(lua, &dialogs, "answer_prompt", ctx, |lua, ctx, options: Option<Table>| async move {
        ctx.require(Permission::Packets)?;
        let opts: AnswerPromptOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("dialogs.answer_prompt(): {e}")))?,
            None => AnswerPromptOptions::default(),
        };
        let timeout = seconds_option(opts.timeout, Duration::from_secs(15));
        let yes = !opts.choice.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("no"));
        let contains = opts.contains.unwrap_or_default();
        let until = Instant::now() + timeout;
        let mut listener = ctx.packets.listen(ctx.host.clone());
        loop {
            let next = tokio::time::timeout(until.saturating_duration_since(Instant::now()), listener.recv()).await;
            ctx.guard.waited();
            let packet = match next {
                Err(_) => return Ok(false),
                Ok(Ok(pkt)) if pkt.direction == PacketDirection::Received && !pkt.injected => pkt,
                Ok(Ok(_) | Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
            };
            let Some(answer) = extract_prompt_answer(&packet.text, yes) else {
                continue;
            };
            if !contains.is_empty() && !packet.text.contains(&contains) {
                continue;
            }
            if answer.is_empty() {
                ctx.log(LogLevel::Info, "Declined prompt (No)".into());
                return Ok(true);
            }
            let ok = send(&ctx, answer).await?;
            if ok {
                let label = if yes { "Yes" } else { "No" };
                ctx.log(LogLevel::Info, format!("Answered prompt ({label}) with '{answer}'"));
            }
            return Ok(ok);
        }
    })?;
    add(lua, &dialogs, "interact_object", ctx, |lua, ctx, options: Table| async move {
        ctx.require(Permission::Packets)?;
        let opts: InteractObjectOptions =
            lua.from_value(Value::Table(options)).map_err(|e| runtime(format!("dialogs.interact_object(): {e}")))?;
        let map = ctx.map().await?.id;
        let mut tries: std::collections::HashMap<(u8, u32), u32> = std::collections::HashMap::new();
        let mut interacted = 0u32;
        let spawn_deadline = Instant::now() + MAP_ENTITY_WAIT;
        loop {
            let here = ctx.player().await?.position;
            let best = ctx
                .entities()
                .await?
                .into_iter()
                .filter_map(|entity| match entity {
                    Entity::Item(item) if u32::from(item.vnum) == opts.vnum => Some((0u8, item.id, item.position, item.name)),
                    Entity::Npc(npc) if u32::from(npc.vnum) == opts.vnum => Some((1u8, npc.id, npc.position, npc.name)),
                    _ => None,
                })
                .filter(|(kind, id, _, _)| tries.get(&(*kind, *id)).copied().unwrap_or(0) < LEVER_TRIES)
                .map(|(kind, id, pos, name)| (distance(here, pos), kind, id, pos, name))
                .filter(|(far, _, _, _, _)| opts.radius.is_none_or(|r| r <= 0.0 || f64::from(*far) <= r))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, kind, id, pos, name)) = best else {
                // Right after entering a map, NPCs and quest objects can take a moment to stream in.
                if interacted == 0 && Instant::now() < spawn_deadline {
                    ctx.sleep(POLL).await;
                    continue;
                }
                if interacted == 0 {
                    ctx.log(LogLevel::Warn, format!("dialogs.interact_object(): no NPC/item with vnum {} found on map {map}", opts.vnum));
                }
                break;
            };
            *tries.entry((kind, id)).or_default() += 1;
            ctx.log(LogLevel::Info, format!("Interacting with {name} (#{}, id={id}) at {}, {}", opts.vnum, pos.x, pos.y));
            if walk_until(&ctx, pos, if kind == 0 { 1.0 } else { 2.0 }, WALK_TIMEOUT).await? == Walked::MapChanged {
                break;
            }
            let me = ctx.player().await?.id;
            let packets =
                if kind == 0 { vec![format!("get 1 {me} {id}")] } else { vec![format!("ncif 2 {id}"), format!("npc_req 2 {id}")] };
            if interact_progress(&ctx, &format!("Object #{id}"), &packets).await? {
                interacted += 1;
                tries.insert((kind, id), LEVER_TRIES);
            }
            if ctx.map().await?.id != map {
                break;
            }
        }
        Ok(interacted)
    })?;
    api.set("dialogs", dialogs)
}

fn install_timespace(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let timespace = lua.create_table()?;
    add(lua, &timespace, "enter", ctx, |lua, ctx, options: Option<Table>| async move {
        ctx.require(Permission::Packets)?;
        // The score of the last time-space, if its reward was never taken.
        ctx.score.lock().unwrap().take();
        let options: EnterOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("timespace.enter(): {e}")))?,
            None => EnterOptions::default(),
        };
        let window = seconds_option(options.timeout, TIME_SPACE_WINDOW);
        // Listening before walking: the window comes as soon as the walk ends on the stone.
        let mut listener = ctx.packets.listen(ctx.host.clone());
        let stone = match options.stone {
            Some(CellArg { x, y }) => Some(Position { x: coordinate(x)?, y: coordinate(y)? }),
            None => None,
        };
        if let Some(stone) = stone
            && walk_until(&ctx, stone, 0.0, WALK_TIMEOUT).await? != Walked::Arrived
        {
            return Ok(false);
        }
        let until = Instant::now() + window;
        let mut shown = next_received(&ctx, &mut listener, "rbr", (Instant::now() + TIME_SPACE_ASK_AGAIN).min(until)).await?;
        if shown.is_none() && stone.is_some() {
            // It stood there already, so the game did not ask: ask as it does.
            send(&ctx, "wreq").await?;
        }
        if shown.is_none() {
            shown = next_received(&ctx, &mut listener, "rbr", until).await?;
        }
        if shown.is_none() {
            return Ok(false);
        }
        drop(listener);
        let from = ctx.map().await?.id;
        // Watching for the offer to start before entering: it may come at once.
        if options.start.unwrap_or(true) {
            start_time_space(&ctx, true, None).await?;
        } else {
            ctx.starter.lock().unwrap().take();
        }
        Ok(send(&ctx, "wreq 1").await? && map_change(&ctx, from, TIME_SPACE_MOVE).await?)
    })?;
    add(lua, &timespace, "start", ctx, |_, ctx, timeout: Option<f64>| async move {
        ctx.require(Permission::Packets)?;
        start_time_space(&ctx, false, Some(seconds_option(timeout, Duration::ZERO))).await
    })?;
    add(lua, &timespace, "pull_levers", ctx, |lua, ctx, options: Option<Table>| async move {
        ctx.require(Permission::Packets)?;
        let options: LeverOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("timespace.pull_levers(): {e}")))?,
            None => LeverOptions::default(),
        };
        let levers: Vec<u16> = match options.vnum {
            OneOrMany::None => LEVERS.to_vec(),
            OneOrMany::One(vnum) => vec![vnum as u16],
            OneOrMany::Many(vnums) => vnums.into_iter().map(|vnum| vnum as u16).collect(),
        };
        let map = ctx.map().await?.id;
        let mut tries: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
        let mut pulled = 0;
        loop {
            let here = ctx.player().await?.position;
            let lever = ctx
                .entities()
                .await?
                .into_iter()
                .filter_map(|entity| match entity {
                    Entity::Item(item) if levers.contains(&item.vnum) => Some(item),
                    _ => None,
                })
                .filter(|item| tries.get(&item.id).copied().unwrap_or(0) < LEVER_TRIES)
                .map(|item| (distance(here, item.position), item))
                .filter(|(far, _)| options.radius.is_none_or(|radius| f64::from(*far) <= radius))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, lever)) = lever else { break };
            *tries.entry(lever.id).or_default() += 1;
            if walk_until(&ctx, lever.position, 1.0, WALK_TIMEOUT).await? == Walked::MapChanged {
                break;
            }
            if pull_lever(&ctx, lever.id).await? {
                pulled += 1;
                // It may still be on the list as it was, until the server says otherwise.
                tries.insert(lever.id, LEVER_TRIES);
            }
            if ctx.map().await?.id != map {
                break;
            }
        }
        Ok(pulled)
    })?;
    add(lua, &timespace, "reward", ctx, |_, ctx, timeout: Option<f64>| async move {
        ctx.require(Permission::Packets)?;
        // The reward is there once the server sent the score; a portal step may have seen it.
        if ctx.score.lock().unwrap().take().is_none() {
            let wait = seconds_option(timeout, TIME_SPACE_SCORE);
            let mut listener = ctx.packets.listen(ctx.host.clone());
            if next_received(&ctx, &mut listener, "score", Instant::now() + wait).await?.is_none() {
                ctx.log(LogLevel::Warn, format!("No score came within {:.0} s: the time-space is not over", wait.as_secs_f64()));
                return Ok(false);
            }
        }
        send(&ctx, "rsel").await
    })?;
    add(lua, &timespace, "leave", ctx, |_, ctx, timeout: Option<f64>| async move {
        ctx.require(Permission::Packets)?;
        let from = ctx.map().await?.id;
        Ok(send(&ctx, "escape").await? && map_change(&ctx, from, seconds_option(timeout, TIME_SPACE_MOVE)).await?)
    })?;
    add(lua, &timespace, "clear", ctx, |lua, ctx, options: Option<Table>| async move {
        ctx.require(Permission::Packets)?;
        let opts: ClearTimeSpaceOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("timespace.clear(): {e}")))?,
            None => ClearTimeSpaceOptions::default(),
        };
        let rush = opts.mode.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("rush_to_exit"));
        let req_item = opts.required_item.filter(|&v| v > 0);
        let req_count = opts.required_count.unwrap_or(1).max(1);
        let deadline = Instant::now() + seconds_option(opts.timeout, Duration::from_secs(900));

        ctx.score.lock().unwrap().take();
        ctx.packets.timespace.lock().unwrap().clear_score();
        let _combat_guard = TsCombatGuard::enter(&ctx);
        let mut listener = ctx.packets.listen(ctx.host.clone());
        // Seed room grid from passive TimeSpaceTracker so `already inside` starts still know the layout.
        let (mut rooms, mut current_room) = {
            let tracked = ctx.packets.timespace.lock().unwrap();
            (tracked.rooms.clone(), tracked.current_room)
        };
        let mut got_score = false;

        // ALWAYS arm `#rstart` auto-accept, even when starting `already inside`!
        start_time_space(&ctx, true, None).await?;

        let drain = |listener: &mut super::PacketListener,
                     rooms: &mut std::collections::HashMap<(i32, i32), i32>,
                     current_room: &mut Option<(i32, i32)>,
                     got_score: &mut bool| {
            while let Some(pkt) = listener.try_recv() {
                if pkt.direction != PacketDirection::Received {
                    continue;
                }
                if let Some((gx, gy, status)) = parse_rsfn(&pkt.text) {
                    rooms.insert((gx, gy), status);
                } else if let Some((gx, gy)) = parse_rsfp(&pkt.text) {
                    if gy >= 0 {
                        *current_room = Some((gx, gy));
                    }
                } else if pkt.text.split(' ').next() == Some("score") {
                    *got_score = true;
                }
            }
        };

        // Step 1: Enter the Time-Space from its stone if provided.
        if let Some(stone_arg) = opts.stone {
            let stone = Position { x: coordinate(stone_arg.x)?, y: coordinate(stone_arg.y)? };
            if walk_until(&ctx, stone, 0.0, WALK_TIMEOUT).await? != Walked::Arrived {
                return Ok(false);
            }
            let rbr_until = Instant::now() + TIME_SPACE_WINDOW;
            let mut rbr_seen = false;
            let ask_at = Instant::now() + TIME_SPACE_ASK_AGAIN;
            let mut asked = false;
            while Instant::now() < rbr_until {
                while let Some(pkt) = listener.try_recv() {
                    if pkt.direction == PacketDirection::Received && pkt.text.split(' ').next() == Some("rbr") {
                        rbr_seen = true;
                    }
                }
                if rbr_seen {
                    break;
                }
                if !asked && Instant::now() >= ask_at {
                    asked = true;
                    let _ = send(&ctx, "wreq").await?;
                }
                ctx.sleep(POLL).await;
            }
            if !rbr_seen {
                return Ok(false);
            }
            let world_map = ctx.map().await?.id;
            start_time_space(&ctx, true, None).await?;
            if !send(&ctx, "wreq 1").await? || !map_change(&ctx, world_map, TIME_SPACE_MOVE).await? {
                return Ok(false);
            }
            ctx.sleep(Duration::from_millis(600)).await;
            drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
            ctx.log(LogLevel::Info, format!("Entered Time-Space ({} rooms mapped, start={current_room:?})", rooms.len()));
        } else {
            ctx.log(LogLevel::Info, format!("Resuming Time-Space already inside ({} rooms known, current={current_room:?})", rooms.len()));
        }

        let mut visited: HashSet<(i32, i32)> = HashSet::new();
        let mut last_dir: Option<(i32, i32)> = None;

        // Step 2: Explore & clear rooms until `score` arrives.
        while Instant::now() < deadline && !got_score && ctx.score.lock().unwrap().is_none() {
            drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
            if got_score || ctx.score.lock().unwrap().is_some() {
                break;
            }
            if ctx.player().await.is_ok_and(|p| p.hp.percent == 0) {
                ctx.log(LogLevel::Warn, "Died inside Time-Space — aborting".into());
                return Ok(false);
            }
            // Wait briefly for room monsters/portals to appear (waves can spawn 1.5-2.5s after entering).
            let spawn_end = Instant::now() + Duration::from_millis(2500);
            while Instant::now() < spawn_end {
                drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
                if got_score {
                    break;
                }
                let has_mob = has_living_ts_monsters(&ctx).await?;
                let has_portal = ctx.map().await.is_ok_and(|m| !m.portals.is_empty());
                if has_mob && has_portal {
                    break;
                }
                ctx.sleep(POLL).await;
            }
            if got_score {
                break;
            }
            if let Some(room) = current_room {
                visited.insert(room);
            }

            // Pull any levers in the current room.
            let _ = pull_levers_in_room(&ctx).await?;
            drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
            if got_score {
                break;
            }

            // Fight until portals unlock (and in ClearAll mode, until all room monsters are cleared).
            loop {
                drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
                if got_score || ctx.score.lock().unwrap().is_some() || Instant::now() >= deadline {
                    break;
                }
                if ctx.player().await.is_ok_and(|p| p.hp.percent == 0) {
                    return Ok(false);
                }
                let map = ctx.map().await?;
                // Back-portals to previous rooms often stay permanently locked (type 1) even after
                // clearing a room, so a room is locked only when ALL portals are still locked.
                let locked = !map.portals.is_empty() && map.portals.iter().all(|p| matches!(p.portal_type, 1 | 5));
                let has_enemies = has_living_ts_monsters(&ctx).await?;
                let need_item = match req_item {
                    Some(vnum) => inventory_vnum_count(&ctx, vnum).await? < req_count,
                    None => false,
                };
                let should_fight = locked || (has_enemies && (!rush || need_item));
                if !should_fight {
                    break;
                }
                if has_enemies {
                    let _ = fight_burst(&ctx, 1.5, 22.0).await?;
                    let _ = pull_levers_in_room(&ctx).await?;
                } else {
                    // Survive/timer room or delayed wave: wait briefly for portals to unlock or mobs to spawn.
                    ctx.sleep(Duration::from_millis(600)).await;
                }
            }
            if got_score || ctx.score.lock().unwrap().is_some() {
                break;
            }

            // Pick up any required quest drops (e.g. Sticky Clay) and configured drops in this room
            // before walking into the next portal.
            let _ = loot_ts_room(&ctx, req_item, deadline).await?;
            drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
            if got_score || ctx.score.lock().unwrap().is_some() {
                break;
            }

            // Pick the next open portal using `rsfn`/`rsfp` room graph + wall direction.
            let map = ctx.map().await?;
            let open_portals: Vec<Portal> = map.portals.iter().filter(|p| !matches!(p.portal_type, 1 | 5)).cloned().collect();
            if open_portals.is_empty() {
                ctx.sleep(Duration::from_millis(500)).await;
                continue;
            }
            let item_ok = match req_item {
                Some(vnum) => inventory_vnum_count(&ctx, vnum).await? >= req_count,
                None => true,
            };

            let chosen = if let Some(room) = current_room {
                type GridStep = (i32, i32);
                let annotated: Vec<(Portal, GridStep, GridStep)> = open_portals
                    .iter()
                    .map(|p| {
                        let dir = portal_wall_dir(p.position, map.width, map.height);
                        (p.clone(), dir, (room.0 + dir.0, room.1 + dir.1))
                    })
                    .collect();

                // 1. Direct neighbor that exists in `rsfn` and hasn't been visited yet.
                annotated
                    .iter()
                    .find(|(_, _, nb)| rooms.contains_key(nb) && !visited.contains(nb))
                    // 2. Exit portal (outside `rsfn` grid or exit portal_type) once required item is collected.
                    .or_else(|| {
                        item_ok.then(|| annotated.iter().find(|(p, _, nb)| !rooms.contains_key(nb) || matches!(p.portal_type, 3 | 4)))?
                    })
                    // 3. BFS backtrack toward any remaining unvisited room.
                    .or_else(|| {
                        let dir = next_dir_to_unvisited(room, &rooms, &visited)?;
                        annotated.iter().find(|(_, d, _)| *d == dir)
                    })
                    // 4. Fallback: exit portal or any non-backtracking portal.
                    .or_else(|| annotated.iter().find(|(_, _, nb)| !rooms.contains_key(nb)))
                    .or_else(|| {
                        let rev = last_dir.map(|(dx, dy)| (-dx, -dy));
                        annotated.iter().find(|(_, d, _)| Some(*d) != rev)
                    })
                    .or_else(|| annotated.first())
                    .map(|(p, d, _)| (p.clone(), *d))
            } else {
                // Even if `rsfn`/`rsfp` wasn't observed yet, avoid immediately backtracking through the entry wall.
                let rev = last_dir.map(|(dx, dy)| (-dx, -dy));
                open_portals
                    .iter()
                    .find(|p| matches!(p.portal_type, 3 | 4))
                    .or_else(|| open_portals.iter().find(|p| Some(portal_wall_dir(p.position, map.width, map.height)) != rev))
                    .or_else(|| open_portals.first())
                    .map(|p| (p.clone(), portal_wall_dir(p.position, map.width, map.height)))
            };

            let Some((portal, dir)) = chosen else {
                ctx.sleep(Duration::from_millis(500)).await;
                continue;
            };
            last_dir = Some(dir);
            ctx.log(
                LogLevel::Info,
                format!("TS room {current_room:?}: taking portal at ({}, {}) dir={dir:?}", portal.position.x, portal.position.y),
            );
            let cell = lua.create_table()?;
            cell.set("x", portal.position.x)?;
            cell.set("y", portal.position.y)?;
            let moved = use_portal(&ctx, Value::Table(cell)).await?;
            drain(&mut listener, &mut rooms, &mut current_room, &mut got_score);
            if got_score || ctx.score.lock().unwrap().is_some() {
                break;
            }
            if !moved {
                ctx.sleep(Duration::from_millis(500)).await;
            } else {
                ctx.sleep(Duration::from_millis(400)).await;
            }
        }

        // Step 3: Claim reward (`rsel`) and leave (`escape`).
        if !got_score && ctx.score.lock().unwrap().take().is_none() {
            if next_received(&ctx, &mut listener, "score", Instant::now() + Duration::from_secs(5)).await?.is_none() {
                ctx.log(LogLevel::Warn, "Time-Space ended without a score packet".into());
                return Ok(false);
            }
        } else {
            ctx.score.lock().unwrap().take();
        }
        let _ = send(&ctx, "rsel").await?;
        ctx.sleep(Duration::from_secs(2)).await;
        let from = ctx.map().await?.id;
        Ok(send(&ctx, "escape").await? && map_change(&ctx, from, TIME_SPACE_MOVE).await?)
    })?;
    api.set("timespace", timespace)
}

// ---- all of it, and other characters -------------------------------------------------------------

#[derive(Default, Deserialize)]
struct ClaimQuestRewardOptions {
    #[serde(default)]
    quest_id: u32,
    #[serde(default)]
    slot: u8,
}

fn install_quests(lua: &Lua, api: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let quests = lua.create_table()?;
    add_sync(lua, &quests, "has", ctx, |_, ctx, quest_id: Option<u32>| {
        ctx.ensure_quest_capture();
        Ok(ctx.packets.quests.lock().unwrap().has(quest_id.unwrap_or(0)))
    })?;
    add_sync(lua, &quests, "completed", ctx, |_, ctx, quest_id: Option<u32>| {
        ctx.ensure_quest_capture();
        Ok(ctx.packets.quests.lock().unwrap().is_completed(quest_id.unwrap_or(0)))
    })?;
    add_sync(lua, &quests, "count", ctx, |_, ctx, ()| {
        ctx.ensure_quest_capture();
        Ok(ctx.packets.quests.lock().unwrap().active_count() as u32)
    })?;
    add_sync(lua, &quests, "secondary_count", ctx, |_, ctx, ()| {
        ctx.ensure_quest_capture();
        Ok(ctx.packets.quests.lock().unwrap().secondary_count() as u32)
    })?;
    add(lua, &quests, "claim_reward", ctx, |lua, ctx, options: Option<Table>| async move {
        ctx.require(Permission::Packets)?;
        ctx.ensure_quest_capture();
        let opts: ClaimQuestRewardOptions = match options {
            Some(table) => lua.from_value(Value::Table(table)).map_err(|e| runtime(format!("quests.claim_reward(): {e}")))?,
            None => ClaimQuestRewardOptions::default(),
        };
        let slots: Vec<u32> = if opts.slot > 0 {
            vec![u32::from(opts.slot)]
        } else {
            let tracked = ctx.packets.quests.lock().unwrap().claimable_slots(opts.quest_id);
            if !tracked.is_empty() {
                tracked.into_iter().map(|(slot, _)| slot).collect()
            } else {
                // Default to main quest slot 1 when no `qstlist` was observed yet (`qt 4 1` only claims a completed quest).
                vec![1]
            }
        };
        let mut listener = ctx.packets.listen(ctx.host.clone());
        let mut claimed_any = false;
        for (idx, slot) in slots.iter().copied().enumerate() {
            if idx > 0 {
                ctx.sleep(Duration::from_millis(350)).await;
            }
            let pkt = format!("qt 4 {slot}");
            if !send(&ctx, &pkt).await? {
                ctx.log(LogLevel::Warn, format!("quests.claim_reward(): could not send '{pkt}'"));
                continue;
            }
            claimed_any = true;
            ctx.log(LogLevel::Info, format!("Claiming quest reward in slot {slot} ('{pkt}')"));
            // Wait briefly for the server's reward confirmation (`qr` / `qsti` / `qstlist`) so the next quest starts before continuing.
            let until = Instant::now() + Duration::from_millis(1200);
            loop {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let next = tokio::time::timeout(remaining, listener.recv()).await;
                ctx.guard.waited();
                match next {
                    Err(_) => break,
                    Ok(Ok(packet)) if packet.direction == PacketDirection::Received && !packet.injected => {
                        let header = packet.text.split_whitespace().next().unwrap_or("");
                        if matches!(header, "qr" | "qsti" | "qstlist") {
                            break;
                        }
                    }
                    Ok(Ok(_) | Err(RecvError::Lagged(_))) => continue,
                    Ok(Err(RecvError::Closed)) => return Err(runtime("the client is gone")),
                }
            }
        }
        Ok(claimed_any)
    })?;
    api.set("quests", quests)
}

/// What is about one client: the character, its map, bags, skills, companions and bot,
/// and looking around; with `own`, its packets, login and friends too. Without, it is what
/// `client()` gives for another character.
fn game_api(lua: &Lua, ctx: &Arc<Ctx>, own: bool) -> LuaResult<Table> {
    let api = lua.create_table()?;
    install_player(lua, &api, ctx)?;
    install_map(lua, &api, ctx)?;
    install_skills(lua, &api, ctx)?;
    install_inventory(lua, &api, ctx)?;
    install_companions(lua, &api, ctx)?;
    install_bot(lua, &api, ctx)?;
    install_quests(lua, &api, ctx)?;
    install_queries(lua, &api, ctx)?;
    if own {
        install_packets(lua, &api, ctx)?;
        install_login(lua, &api, ctx)?;
        install_dialogs(lua, &api, ctx)?;
        install_timespace(lua, &api, ctx)?;
    }
    Ok(api)
}

/// The characters a macro plays: `party.<key>` for each of them (`party.self` where there are
/// none, as for the checks of triggers), `party.all()`, `party.member(key)`, `party.each(fn)`,
/// and `together(fn, …)` to do things at the same time.
fn install_team(lua: &Lua, globals: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    let names: std::collections::HashMap<String, String> =
        ctx.host.clients().into_iter().filter_map(|client| Some((client.id, client.game?.player.name))).collect();
    let roles: Vec<(String, Arc<Ctx>)> = match ctx.party.is_empty() {
        true => vec![("self".into(), ctx.clone())],
        false => ctx
            .party
            .iter()
            .map(|(role, client_id, link)| {
                let member = match *client_id == ctx.client_id {
                    true => ctx.clone(),
                    false => Arc::new(ctx.for_client(client_id.clone(), link.clone())),
                };
                (role.clone(), member)
            })
            .collect(),
    };
    let party = lua.create_table()?;
    let mut members: Vec<(String, Table)> = Vec::new();
    for (role, member) in roles {
        let table = game_api(lua, &member, false)?;
        table.set("character", role.as_str())?;
        table.set("client_id", member.client_id.as_str())?;
        table.set("name", names.get(&member.client_id).cloned())?;
        party.set(role.as_str(), table.clone())?;
        members.push((role, table));
    }

    let list: Vec<Table> = members.iter().map(|(_, table)| table.clone()).collect();
    let all = list.clone();
    party.set("all", lua.create_function(move |lua, ()| lua.create_sequence_from(all.clone()))?)?;
    party.set(
        "member",
        lua.create_function(move |_, role: String| match members.iter().find(|(known, _)| *known == role) {
            Some((_, table)) => Ok(table.clone()),
            None => Err(runtime(format!("this macro has no character '{role}'"))),
        })?,
    )?;
    add(lua, &party, "each", ctx, move |_, _, function: Function| {
        let list = list.clone();
        async move {
            futures_util::future::try_join_all(list.into_iter().map(|member| function.call_async::<()>(member))).await?;
            Ok(())
        }
    })?;
    globals.set("party", party)?;

    add(lua, globals, "together", ctx, |_, _, functions: Variadic<Function>| async move {
        futures_util::future::try_join_all(functions.iter().map(|function| function.call_async::<()>(()))).await?;
        Ok(())
    })
}

/// A character of this NosVibeBOT, as `clients()` lists them.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OtherClient {
    id: String,
    name: String,
    level: u8,
    map_id: u32,
    map_name: String,
    bot_running: bool,
}

fn install_party(lua: &Lua, globals: &Table, ctx: &Arc<Ctx>) -> LuaResult<()> {
    add_sync(lua, globals, "clients", ctx, |lua, ctx, ()| {
        ctx.require(Permission::Party)?;
        let clients: Vec<OtherClient> = ctx
            .host
            .clients()
            .into_iter()
            .filter_map(|client| {
                let game = client.game?;
                Some(OtherClient {
                    id: client.id,
                    name: game.player.name,
                    level: game.player.level,
                    map_id: game.map.id,
                    map_name: game.map.name,
                    bot_running: client.bot_running,
                })
            })
            .collect();
        to_lua(lua, &clients)
    })?;
    add_sync(lua, globals, "client", ctx, |lua, ctx, wanted: String| {
        ctx.require(Permission::Party)?;
        let found =
            ctx.host.clients().into_iter().find(|client| {
                client.id == wanted || client.game.as_ref().is_some_and(|game| game.player.name.eq_ignore_ascii_case(&wanted))
            });
        let Some(client) = found else { return Ok(Value::Nil) };
        let Some(link) = ctx.host.link(&client.id) else { return Ok(Value::Nil) };
        let other = Arc::new(ctx.for_client(client.id, link));
        Ok(Value::Table(game_api(lua, &other, false)?))
    })?;
    Ok(())
}

#[cfg(test)]
mod quest_helper_tests {
    use super::*;

    #[test]
    fn formats_npc_run_packets_with_live_entity_id() {
        assert_eq!(format_npc_run_packet("n_run 14 0", 10890), Some("n_run 14 0 2 10890".into()));
        assert_eq!(format_npc_run_packet("shopping 0 0 2 {id}", 10890), Some("shopping 0 0 2 10890".into()));
        assert_eq!(format_npc_run_packet("   ", 10890), None);
    }

    #[test]
    fn extracts_yes_and_no_responses_from_prompts() {
        assert_eq!(extract_prompt_answer("dlgi #n_run^10^0 #n_run^10^1 100 0", true), Some("#n_run^10^0"));
        assert_eq!(extract_prompt_answer("dlgi #n_run^10^0 #n_run^10^1 100 0", false), Some("#n_run^10^1"));
        assert_eq!(extract_prompt_answer("dlgi #u_i^1^7^2^0^1 0 100 0", false), Some(""));
        assert_eq!(extract_prompt_answer("rp 86 10 20 #u_i^1^7^2^0^1", true), Some("#u_i^1^7^2^0^1"));
        assert_eq!(extract_prompt_answer("rp 86 10 20 #u_i^1^7^2^0^1", false), Some(""));
        assert_eq!(extract_prompt_answer("qna #guri^720^1^55 Do you accept?", true), Some("#guri^720^1^55"));
        assert_eq!(extract_prompt_answer("qna #guri^720^1^55 Do you accept?", false), Some(""));
        assert_eq!(extract_prompt_answer("qnamli 8 #guri^503 2390 0 0 0", true), Some("#guri^503"));
        assert_eq!(extract_prompt_answer("say 1 2 0 hello", true), None);
    }
}
