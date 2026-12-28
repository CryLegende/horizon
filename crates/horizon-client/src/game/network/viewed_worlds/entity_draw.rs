//! Render copies, kept by the viewed level. Never add them to the player's lists: two
//! levels can use the same entity id. Only the server moves them. Posing runs once a tick
//! even when several cameras draw the same mob.
use super::{
    entities::{ViewedEntities, ViewedEntity},
    worlds::{ViewedWorld, ViewedWorlds, stored_state},
};
use crate::game::{
    Game,
    armor_stands::stand_pose,
    boats::{Boat, any_boat_wood},
    entity_culling::at as position,
    frames::frame_item_pose,
    minecarts::{CartKind, Minecart},
    orb_draw::orb_vertices,
    remote, remote_mob_data,
    remote_objects::{boat_value, cart_value, painting_facing, rot_lerp, stand_value},
    villager_client, wire_entity_id_to_u32,
};
use glam::{DVec3, Mat4};
use horizon_assets::item_model::DisplayContext;
use horizon_client::{
    block_entity_render::{diffuse_lights, vertex_light},
    camera,
    entities::{ArmorStand, ExperienceOrb, Painting},
    item_render,
    mesher::Vertex,
    mobs::{Mob, render},
};
use horizon_client_render::render_views::WorldView;
use horizon_core::geometry::Vec3;
use horizon_protocol::entity_data::Value;

/// There can be eight different cameras, each seeing thousands of entities in a single
/// column. Bound the scratch geometry per camera and give nearby models first use of it.
const MAX_VERTICES: usize = 16 * 1024 * 1024 / size_of::<Vertex>();

fn vec3([x, y, z]: [f64; 3]) -> Vec3 {
    Vec3::new(x, y, z)
}

pub(super) enum Model {
    Mob(Box<Mob>),
    Boat(Box<Boat>),
    Cart(Box<Minecart>),
}

impl ViewedEntities {
    pub(super) fn clear_models(&mut self) {
        for entity in self.entities.values_mut() {
            entity.model.take();
        }
    }
}

impl ViewedWorlds {
    pub(in crate::game) fn tick_entities(&mut self) {
        if self.wanted.is_empty() {
            return;
        }
        for (_, level) in self.worlds.values_mut() {
            if !self.wanted.contains(&level.key) {
                continue;
            }
            for e in level.entities.entities.values_mut() {
                e.ticks = e.ticks.wrapping_add(1);
                let m = match e.model.get_mut() {
                    Some(Model::Mob(m)) => m,
                    Some(Model::Boat(b)) => {
                        b.previous = b.position;
                        b.position = vec3(e.position);
                        b.previous_yaw = b.yaw;
                        b.yaw = e.rotation.0;
                        b.paddle_controller = !e.passengers.is_empty();
                        for side in 0..2 {
                            b.paddles[side] = if b.paddle_state(side) {
                                b.paddles[side] + std::f32::consts::PI / 8.0
                            } else {
                                0.0
                            };
                        }
                        b.tick_bubble_wobble();
                        continue;
                    }
                    Some(Model::Cart(c)) => {
                        c.previous = c.position;
                        c.position = vec3(e.position);
                        c.previous_yaw = c.yaw;
                        c.yaw = e.rotation.0;
                        c.pitch = e.rotation.1;
                        continue;
                    }
                    None => continue,
                };
                m.age = e.ticks;
                m.previous = m.position;
                m.previous_yaw = m.yaw;
                m.previous_body_yaw = m.body_yaw;
                m.previous_head_yaw = m.head_yaw;
                m.previous_head_pitch = m.head_pitch;
                m.previous_limb_speed = m.limb_speed;
                m.extra.previous_velocity = m.velocity;
                m.position = vec3(e.position);
                m.velocity = vec3(e.velocity);
                (m.yaw, m.head_pitch, m.head_yaw) = e.rotation;
                m.on_ground = e.on_ground;
                m.body_rotation_tick();
                remote::walk_animation(m);
                if render::avatar(m) {
                    m.tick_avatar_pose(m.fluids.in_water);
                }
            }
        }
    }
}

impl Game<'_> {
    pub(super) fn viewed_entity_geometry(
        &self,
        level: &ViewedWorld,
        view: &WorldView,
        partial: f32,
        far: f32,
    ) -> Vec<Vertex> {
        let mut out = Vec::new();
        let Some(r) = &self.remote else { return out };
        let Some(types) = r.builtin.get("minecraft:entity_type") else {
            return out;
        };
        let frustum = view.frustum(far);
        let mut visible = Vec::new();
        for (&id, entity) in &level.entities.entities {
            let at = DVec3::from_array(entity.position);
            if !at.is_finite() || at.abs().max_element() > 1_000_000_000.0 {
                continue;
            }
            let relative = at - view.camera;
            let scale = self
                .remote_attribute_value("minecraft:scale", &entity.attributes)
                .unwrap_or(1.0) as f32;
            if frustum.intersects_sphere(relative.as_vec3(), 16.0 * scale.max(1.0)) {
                visible.push((
                    relative.length_squared(),
                    id,
                    entity,
                    relative.as_vec3(),
                    scale,
                ));
            }
        }
        visible.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let atlas = |name: &str| {
            self.gui
                .atlas
                .sprites
                .get(name)
                .map(|r| [r.u0, r.v0, r.u1, r.v1])
        };
        for (_, id, e, relative, scale) in visible {
            let Some(kind) = types.name(e.kind) else {
                continue;
            };
            let before = out.len();
            let ty = if kind == "minecraft:player" {
                self.res.player_type().clone()
            } else {
                self.res.mob_types().get(kind).cloned()
            };
            let id = wire_entity_id_to_u32(id);
            if let Some(ty) = ty {
                let Model::Mob(mob) = e.model.get_or_init(|| {
                    let mut m = Box::new(Mob::new_remote(id, ty, vec3(e.position), e.rotation.2));
                    remote_mob_data::client_defaults(&mut m);
                    (m.yaw, m.previous_yaw) = (e.rotation.0, e.rotation.0);
                    (m.head_pitch, m.previous_head_pitch) = (e.rotation.1, e.rotation.1);
                    m.on_ground = e.on_ground;
                    m.velocity = vec3(e.velocity);
                    m.age = e.ticks;
                    m.persistent = true;
                    if kind == "minecraft:player" {
                        // Only skins already resident. Drawing a view never fetches a profile.
                        let (skin, slim) = r
                            .viewed_skin(e.uuid)
                            .filter(|(s, _)| atlas(s).is_some())
                            .unwrap_or_else(|| {
                                let key = horizon_client::tab_list::default_skin(e.uuid);
                                (key, key.contains("/slim/"))
                            });
                        m.skin = Some(skin.to_owned());
                        m.slim = slim;
                    }
                    let mut values: Vec<_> = e
                        .values
                        .iter()
                        .map(|(&i, (s, v))| (i, *s, v.clone()))
                        .collect();
                    values.sort_unstable_by_key(|v| v.0);
                    let _ = villager_client::receive(
                        &mut m,
                        &values,
                        &r.builtin,
                        r.entity_id,
                        &r.professions,
                    );
                    remote_mob_data::apply_registry_data(
                        &mut m,
                        &values,
                        &r.registries,
                        level.world.game_time,
                    );
                    m.extra.model_scale = scale;
                    for (&slot, item) in &e.equipment {
                        m.set_equipment_stack(slot.into(), self.to_stack(item));
                    }
                    Model::Mob(m)
                }) else {
                    continue;
                };
                let packed = Self::mob_packed_light_in(&level.world, mob, partial.into());
                let worn = self.mob_armor_layers(mob);
                let armor = if render::avatar(mob) {
                    self.worn_armor_layers(mob)
                } else {
                    Vec::new()
                };
                render::render_with(
                    mob,
                    partial,
                    view.camera,
                    &atlas,
                    packed,
                    self.res.mob_data(),
                    &worn,
                    &armor,
                    &mut out,
                );
            } else {
                let object = ViewedObject {
                    e,
                    id,
                    relative,
                    scale,
                    partial,
                    level,
                    view,
                };
                self.viewed_object_geometry(kind, object, &mut out);
            }
            if out.len() > MAX_VERTICES {
                out.truncate(before);
                break;
            }
        }
        out
    }

    fn viewed_object_geometry(&self, kind: &str, object: ViewedObject<'_>, out: &mut Vec<Vertex>) {
        let ViewedObject {
            e,
            id,
            relative,
            scale,
            partial,
            level,
            view,
        } = object;
        let world = &level.world;
        let at = vec3(e.position);
        let probe =
            |y: f64| world.light(at.x.floor() as i32, y.floor() as i32, at.z.floor() as i32);
        let value = |index| e.values.get(&index).map(|(_, v)| v);
        match kind {
            "minecraft:armor_stand" => {
                let mut a = ArmorStand::new(id, at, e.rotation.0);
                a.set_body_yaw(e.rotation.2);
                for (&index, (_, v)) in &e.values {
                    stand_value(&mut a, index, v);
                }
                for (&slot, item) in &e.equipment {
                    a.equipment.set(slot.into(), self.to_stack(item));
                }
                a.scale = scale;
                let [x, y, z] = a.light_probe(partial.into(), |x, y, z| world.light(x, y, z));
                let packed = a.render_light(world.light(x, y, z));
                let base = Mat4::from_translation(relative)
                    * stand_pose(&a, world.game_time, partial.into());
                self.armor_stand_vertices(&a, base, packed, false, &Default::default(), None, out);
            }
            "minecraft:experience_orb" => {
                let Some(&sprite) = self
                    .gui
                    .atlas
                    .sprites
                    .get("entity/experience/experience_orb")
                else {
                    return;
                };
                let amount = match value(8) {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                let mut orb = ExperienceOrb::new(id, at, Vec3::ZERO, amount);
                orb.age = e.ticks as i32;
                let packed = orb.render_light(i32::from(probe(orb.light_probe_y())));
                let rotation =
                    camera::view_matrix_rolled(view.yaw, view.pitch, view.roll).transpose();
                let axes = [rotation.x_axis.truncate(), rotation.y_axis.truncate()];
                orb_vertices(
                    &orb,
                    sprite,
                    relative + glam::Vec3::Y * 0.1,
                    axes,
                    partial,
                    packed,
                    out,
                );
            }
            "minecraft:painting" => {
                let Some(&back) = self.gui.atlas.sprites.get("painting/back") else {
                    return;
                };
                let variant = match value(9) {
                    Some(Value::Id(holder)) => holder.saturating_sub(1),
                    _ => 0,
                };
                let Some(variant) = self.remote_painting_variant(variant) else {
                    return;
                };
                let direction = match value(8) {
                    Some(Value::Id(d)) => *d,
                    _ => e.data,
                };
                let pos = e.position.map(|p| p.floor() as i32);
                let painting = Painting {
                    attachment_lifetime: Default::default(),
                    join: Default::default(),
                    id,
                    pos,
                    facing: painting_facing(direction).unwrap_or_default(),
                    variant: variant.id,
                    width: variant.width,
                    height: variant.height,
                    check_interval: 0,
                    size_answer: None,
                };
                self.painting_vertices(
                    &painting,
                    world,
                    view.camera,
                    &mut String::new(),
                    back,
                    vertex_light(probe(at.y)),
                    out,
                );
            }
            "minecraft:item_frame" | "minecraft:glow_item_frame" => {
                let origin =
                    DVec3::from_array(e.position).floor() + DVec3::splat(0.5) - view.camera;
                let facing = match value(8) {
                    Some(Value::Id(d)) => *d,
                    _ => e.data,
                }
                .clamp(0, 5) as usize;
                let rotation = match value(10) {
                    Some(Value::Int(r)) => r.rem_euclid(8) as i8,
                    _ => 0,
                };
                let item = match value(9) {
                    Some(Value::Item(stack)) => self.to_stack(stack),
                    _ => None,
                };
                let invisible = matches!(value(0), Some(Value::Byte(flags)) if flags & 0x20 != 0);
                let glow = kind == "minecraft:glow_item_frame";
                let map = item.as_ref().and_then(crate::game::maps::map_id).is_some();
                let light = probe(at.y);
                if !invisible {
                    self.viewed_frame_vertices(origin, facing, glow, map, light, out);
                }
                if let Some(item) = item {
                    let state = self.resolve_item(&item, DisplayContext::Fixed, None, id as i32);
                    let packed = vertex_light(if glow { 0xFF } else { light });
                    self.submit_item_lit(
                        &state,
                        frame_item_pose(origin, facing, rotation, invisible),
                        packed,
                        diffuse_lights(level.nether_shading()),
                        out,
                    );
                }
            }
            "minecraft:item" => {
                let Some(Value::Item(stack)) = value(8) else {
                    return;
                };
                let Some(stack) = self.to_stack(stack) else {
                    return;
                };
                let state = self.resolve_item(&stack, DisplayContext::Ground, None, id as i32);
                let (lo, hi) = state.bounding_box();
                let age = e.ticks as f32 + partial;
                let phase = (e.uuid as u16) as f32 * (std::f32::consts::TAU / 65536.0);
                let bob = (age / 10.0 + phase).sin() * 0.1 + 0.1;
                let pose = Mat4::from_translation(relative + glam::Vec3::Y * (bob - lo.y + 0.0625))
                    * Mat4::from_rotation_y(item_render::item_spin(age, phase));
                let seed = i64::from(self.pack.item_renderer.item_id(&stack.item))
                    + i64::from(stack.damage);
                let (poses, n) = item_render::cluster_poses_stack(
                    pose,
                    item_render::rendered_amount(stack.count),
                    seed,
                    hi.z - lo.z,
                );
                let packed = vertex_light(probe(
                    at.y + horizon_client::entities::ItemEntity::EYE_HEIGHT,
                ));
                for &pose in &poses[..n] {
                    self.submit_item_lit(
                        &state,
                        pose,
                        packed,
                        diffuse_lights(level.nether_shading()),
                        out,
                    );
                }
            }
            "minecraft:falling_block" => {
                let base = Mat4::from_translation(relative - glam::Vec3::new(0.5, 0.0, 0.5));
                self.block_model_vertices(
                    stored_state(e.data),
                    0,
                    base,
                    vertex_light(probe(at.y + 0.5)),
                    false,
                    out,
                );
            }
            _ => {
                if let Some((wood, chest)) = any_boat_wood(kind) {
                    let Model::Boat(b) = e.model.get_or_init(|| {
                        let mut b = Box::new(Boat::new(id, wood.into(), at, e.rotation.0));
                        b.chest = chest;
                        b.paddle_controller = !e.passengers.is_empty();
                        for (&index, (_, v)) in &e.values {
                            boat_value(&mut b, index, v);
                        }
                        Model::Boat(b)
                    }) else {
                        return;
                    };
                    self.boat_drawer(view.camera, partial.into())(
                        b,
                        &mut String::new(),
                        vertex_light(probe(at.y + 0.3)),
                        false,
                        out,
                    );
                } else if let Some(cart) = CartKind::from_id(kind) {
                    let Some(model) = self.cart_models.models.get(&cart) else {
                        return;
                    };
                    let Some(r) = self.gui.atlas.sprites.get("entity/minecart/minecart") else {
                        return;
                    };
                    let Model::Cart(c) = e.model.get_or_init(|| {
                        let mut c = Box::new(Minecart::new(id, cart, at));
                        (c.yaw, c.previous_yaw, c.pitch) =
                            (e.rotation.0, e.rotation.0, e.rotation.1);
                        for (&index, (_, v)) in &e.values {
                            cart_value(&mut c, index, v, self.pack.assets.registry);
                        }
                        Model::Cart(c)
                    }) else {
                        return;
                    };
                    let p = position(c.previous).lerp(position(c.position), partial.into())
                        - view.camera;
                    let yaw = rot_lerp(partial, c.previous_yaw, c.yaw);
                    self.cart_drawer(partial, world, level.nether_shading())(
                        c,
                        model,
                        [r.u0, r.v0, r.u1, r.v1],
                        p,
                        [yaw, c.pitch],
                        self.minecart_improvements(),
                        None,
                        probe(at.y + 0.35),
                        out,
                    );
                }
            }
        }
    }
}

struct ViewedObject<'a> {
    e: &'a ViewedEntity,
    id: u32,
    relative: glam::Vec3,
    scale: f32,
    partial: f32,
    level: &'a ViewedWorld,
    view: &'a WorldView,
}
