use crate::game::{
    Game, api_values::TryIntoApi, maps::MapData, native_guest_turn_tests::with_guests,
};
use horizon_client::{
    items::ItemStack,
    menu::{Env, Input, Kind, Menu},
};
use horizon_protocol::packets::play;
use mod_api::{Flow, Hooks, ItemPlace, ItemResource, ModEntry, ServerHost, StatType};

const MAP: &str = "minecraft:filled_map";

fn source(game: &mut Game<'_>) -> i32 {
    let mut data = MapData::fresh(4.5, 4.5, 0, "minecraft:overworld");
    data.colors[42] = 18;
    game.new_map_id(data)
}

fn preview(id: i32, operation: u8) -> ItemStack {
    let mut stack = ItemStack::new(MAP, 1);
    stack.data_mut().map_id = Some(id);
    stack.data_mut().map_post_processing = Some(operation);
    stack
}

fn resource(id: i32, operation: u8) -> ItemResource {
    ItemResource::of(&preview(id, operation).try_into_api().unwrap())
}

fn crafted(game: &Game<'_>) -> i32 {
    game.player_stat(game.player(12).unwrap(), StatType::Crafted, MAP)
        .unwrap()
}

fn result(stack: &ItemStack, id: i32, count: u32) {
    assert_eq!(&*stack.item, MAP);
    assert_eq!(stack.count, count);
    let data = stack.data().unwrap();
    assert_eq!(data.map_id, Some(id));
    assert_eq!(data.map_post_processing, None);
}

#[test]
#[ignore = "daily"]
fn nested_map_handouts_publish_only_at_root_and_preserve_unrelated_records() {
    with_guests(|game| {
        let player = game.player(12).unwrap();
        let level = player.level(game).unwrap();
        let menu = player.container_menu(game).unwrap();
        let cursor = menu.cursor();
        let offhand = ItemPlace::MenuSlot { menu, slot: 45 };
        let original = source(game);
        let scale = resource(original, 1);
        let locked = resource(original + 1, 0);
        let outer = game.transaction_open();
        assert_eq!(cursor.insert(game, outer.transaction(), &scale, 2), 2);
        let inner = game.transaction_open();
        assert_eq!(offhand.insert(game, inner.transaction(), &locked, 1), 1);
        game.transaction_close(&inner, true);
        assert_eq!(crafted(game), 0);
        assert_eq!(game.known_last_map_id(), original);
        assert!(level.map_data(game, original + 2).unwrap().locked);
        // Independent createMap can run before a delayed transaction closes.
        let independent = source(game);
        assert_eq!(independent, original + 3);
        game.transaction_close(&outer, false);
        assert!(cursor.stack(game).is_none());
        assert!(offhand.stack(game).is_none());
        assert_eq!(crafted(game), 0);
        assert!(level.map_data(game, original + 1).is_none());
        assert!(level.map_data(game, original + 2).is_none());
        assert_eq!(level.map_data(game, independent).unwrap().colors[42], 18);
        assert_eq!(game.known_last_map_id(), independent);

        let outer = game.transaction_open();
        assert_eq!(cursor.insert(game, outer.transaction(), &scale, 2), 2);
        let child = game.transaction_open();
        assert_eq!(offhand.insert(game, child.transaction(), &locked, 1), 1);
        game.transaction_close(&child, false);
        assert!(offhand.stack(game).is_none());
        assert!(level.map_data(game, original + 2).is_none());
        assert_eq!(offhand.insert(game, outer.transaction(), &locked, 1), 1);
        game.transaction_close(&outer, true);
        assert_eq!(crafted(game), 3);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        result(guest.carried.as_ref().unwrap(), original + 1, 2);
        result(guest.offhand.as_ref().unwrap(), original + 2, 1);
        let copy = level.map_data(game, original + 2).unwrap();
        assert_eq!((copy.scale, copy.locked, copy.center), (1, true, [64, 64]));
        assert_eq!(level.map_data(game, original).unwrap().colors[42], 18);
        assert_eq!(source(game), independent + 1);
    });
}

#[test]
#[ignore = "daily"]
fn menu_map_handout_checks_final_components_equipment_and_refusals() {
    with_guests(|game| {
        let menu = game.player(12).unwrap().container_menu(game).unwrap();
        let original = source(game);
        let lock = resource(original, 0);
        let place = |slot| ItemPlace::MenuSlot { menu, slot };
        game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
            guest.inventory[9] = Some(preview(original, 0));
        });
        let outer = game.transaction_open();
        for slot in [0, 5, 8, 9] {
            // Result, armour, and a matching *preview* that cannot stack with a new id.
            assert_eq!(
                place(slot).insert(game, outer.transaction(), &lock, 1),
                0,
                "slot {slot}"
            );
        }
        assert_eq!(
            place(1).insert(game, outer.transaction(), &resource(i32::MAX, 1), 1),
            0
        );
        assert_eq!(place(1).insert(game, outer.transaction(), &lock, 0), 0);
        assert_eq!(place(1).insert(game, outer.transaction(), &lock, 1), 1);
        assert_eq!(place(10).insert(game, outer.transaction(), &lock, 2), 2);
        game.transaction_close(&outer, true);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        assert_eq!(guest.inventory[9], Some(preview(original, 0)));
        result(guest.craft_grid[0].as_ref().unwrap(), original + 1, 1);
        result(guest.inventory[10].as_ref().unwrap(), original + 2, 2);
        assert!(guest.armor.iter().all(Option::is_none));
        assert_eq!(game.known_last_map_id(), original + 2);
        assert_eq!(crafted(game), 3);
        assert_eq!(
            game.with_map(original + 1, |m| (m.locked, m.colors[42])),
            Some((true, 18))
        );
        assert_eq!(game.with_map(original, |m| m.locked), Some(false));
        // A new insertion of the same preview is a separate take, not a merge.
        assert_eq!(place(2).insert(game, outer.transaction(), &lock, 1), 0);
        assert!(place(2).stack(game).is_none());
    });
}

#[test]
#[ignore = "daily"]
fn mod_result_map_handout_reserves_only_on_a_real_take() {
    with_guests(|game| {
        let id = source(game);
        use horizon_client::containers::ModMenuType;
        static PRESS: std::sync::LazyLock<ModMenuType> = std::sync::LazyLock::new(|| ModMenuType {
            id: "test:map_press",
            slots: 1,
            data_slots: 0,
            results: vec![0],
            inputs: vec![],
            links: None,
            crafting: None,
            player_equipment: false,
        });
        let kind = Kind::Mod(&PRESS);
        let pending = preview(id, 1);
        let mut without_service = pending.clone();
        assert!(!Menu::map_crafted(None, &mut without_service));
        assert_eq!(without_service, pending);
        let maps = game.level_maps();
        let env = Env {
            maps: Some(&maps),
            ..game.menu_env()
        };
        let mut menu = Menu::new(kind);
        menu.set_slot(&env, 0, Some(pending.clone()));
        for i in 0..36 {
            menu.set_player_item(i, Some(ItemStack::new("minecraft:stone", 64)));
        }
        menu.set_player_item(8, Some(pending.clone()));
        menu.click(&env, 0, 0, Input::QuickMove).unwrap();
        assert_eq!(menu.slot(0), Some(&pending));
        assert_eq!(menu.player_item(8), Some(&pending));
        assert!(menu.crafted_counts.is_empty());
        menu.set_player_item(8, None);
        let mut simulation = menu.clone();
        assert_eq!(simulation.quick_move_landing(&env, 0), [36]);
        menu.click(&env, 0, 0, Input::QuickMove).unwrap();
        result(menu.player_item(8).unwrap(), id + 1, 1);
        assert!(menu.slot(0).is_none());
        assert_eq!(menu.take_crafted_counts(), [(MAP.into(), 1)]);
        let made = maps.finish();
        game.register_made_maps(made);
        assert_eq!(game.known_last_map_id(), id + 1);
        assert_eq!(game.with_map(id + 1, |m| m.scale), Some(1));
    });
}

#[test]
#[ignore = "daily"]
fn inventory_map_handouts_do_not_recraft_storage_edits_or_plain_moves() {
    with_guests(|game| {
        let player = game.player(12).unwrap();
        let id = source(game);
        let lock = preview(id, 0).try_into_api().unwrap();
        let rejected = game.transaction_open();
        player
            .set_inventory_slot(game, 40, Some(lock.clone()))
            .unwrap();
        game.transaction_close(&rejected, false);
        assert!(
            game.lan
                .as_ref()
                .unwrap()
                .hub
                .guest(12)
                .unwrap()
                .offhand
                .is_none()
        );
        assert_eq!(crafted(game), 0);

        player.set_inventory_slot(game, 40, Some(lock)).unwrap();
        let finished = game
            .lan
            .as_ref()
            .unwrap()
            .hub
            .guest(12)
            .unwrap()
            .offhand
            .clone()
            .unwrap();
        result(&finished, id + 1, 1);
        assert_eq!(crafted(game), 1);
        let mut more = finished.try_into_api().unwrap();
        more.set_count(2).unwrap();
        player.update_inventory_slot(game, 40, more).unwrap();
        let menu = player.container_menu(game).unwrap();
        let slot = ItemPlace::MenuSlot { menu, slot: 45 };
        let resource = slot.resource(game).unwrap();
        let seal = game.transaction_open();
        assert_eq!(slot.extract(game, seal.transaction(), &resource, 1), 1);
        assert_eq!(
            menu.cursor().insert(game, seal.transaction(), &resource, 1),
            1
        );
        game.transaction_close(&seal, true);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        result(guest.offhand.as_ref().unwrap(), id + 1, 1);
        result(guest.carried.as_ref().unwrap(), id + 1, 1);
        assert_eq!(game.known_last_map_id(), id + 1);
        assert_eq!(crafted(game), 1);

        let pending = preview(i32::MAX, 1);
        player
            .give_stack(game, pending.try_into_api().unwrap())
            .unwrap();
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        assert_eq!(guest.inventory[0].as_ref(), Some(&pending));
        assert_eq!(game.known_last_map_id(), id + 1);
        assert_eq!(crafted(game), 1);
    });
}

struct Veto {
    refund: bool,
}
#[mod_api::__subscriptions]
impl Hooks for Veto {
    fn item_toss(&self, host: &mut dyn ServerHost, event: &mut mod_api::ItemTossEvent) -> Flow {
        if self.refund {
            assert!(event.item.return_on_cancel(host));
        }
        Flow::Cancel
    }
}

#[test]
#[ignore = "daily"]
fn cursor_map_overflow_give_and_toss_share_only_accepted_results() {
    with_guests(|game| {
        let player = game.player(12).unwrap();
        let cursor = player.container_menu(game).unwrap().cursor();
        let original = source(game);
        let scale = resource(original, 1);
        let stone = ItemStack::new("minecraft:stone", 64);
        game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
            guest.carried = Some(stone.clone());
        });
        let seal = game.transaction_open();
        assert_eq!(cursor.insert(game, seal.transaction(), &scale, 2), 2);
        game.transaction_close(&seal, true);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        result(guest.inventory[0].as_ref().unwrap(), original + 1, 2);
        assert_eq!(guest.carried.as_ref(), Some(&stone));
        assert_eq!(crafted(game), 2);
        let lock = preview(original, 0).try_into_api().unwrap();
        let seal = game.transaction_open();
        player.give_stack(game, lock.clone()).unwrap();
        game.transaction_close(&seal, false);
        assert_eq!(game.known_last_map_id(), original + 1);
        assert_eq!(crafted(game), 2);
        game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
            guest.inventory.fill(Some(stone));
        });
        let before = game.dropped.len();
        let mods = vec![ModEntry::new(
            "refuse_map",
            Box::new(Veto { refund: false }),
        )];
        mod_platform::testing::with_mods(mods.into(), || {
            assert_eq!(
                player.drop_stack(game, lock.clone(), true),
                Ok(Some(lock.clone()))
            );
            let seal = game.transaction_open();
            player.give_stack(game, lock.clone()).unwrap();
            assert_eq!(cursor.insert(game, seal.transaction(), &scale, 1), 1);
            game.transaction_close(&seal, true);
        });
        assert_eq!(game.dropped.len(), before);
        assert_eq!(game.known_last_map_id(), original + 1);
        assert_eq!(crafted(game), 2);
        // A listener can request restitution on cancellation. The refund must not
        // point at an id the rejected toss has just returned to the allocator.
        let mods = vec![ModEntry::new("refund_map", Box::new(Veto { refund: true }))];
        mod_platform::testing::with_mods(mods.into(), || {
            player.give_stack(game, lock.clone()).unwrap();
        });
        assert_eq!(
            game.dropped.iter().last().unwrap().stack,
            preview(original, 0)
        );
        assert_eq!(game.known_last_map_id(), original + 1);
        assert_eq!(crafted(game), 2);
        let before = game.dropped.len();
        let seal = game.transaction_open();
        assert_eq!(cursor.insert(game, seal.transaction(), &scale, 2), 2);
        assert_eq!(game.dropped.len(), before);
        game.transaction_close(&seal, true);
        result(&game.dropped.iter().last().unwrap().stack, original + 2, 2);
        assert_eq!(crafted(game), 4);
        player.give_stack(game, lock).unwrap();
        result(&game.dropped.iter().last().unwrap().stack, original + 3, 1);
        assert_eq!(crafted(game), 5);
    });
}

#[derive(Clone, Copy)]
enum Transfer {
    Cursor,
    Scale,
    Insert,
    Set,
    Invalid,
}

#[mod_api::__subscriptions]
impl Hooks for Transfer {
    fn item_stacked_on_other(
        &self,
        _: &dyn mod_api::LoopContext,
        event: &mut mod_api::ItemStackedOnOtherEvent<'_, '_>,
    ) -> Flow {
        let e = &mut event.event;
        match self {
            Self::Cursor | Self::Scale => {
                let mut stack = e.clicked.safe_take(1, 1).unwrap();
                if matches!(self, Self::Scale) {
                    let mut patch = mod_api::Compound::new();
                    patch.insert(
                        "minecraft:map_post_processing".into(),
                        mod_api::Tag::String("scale".into()),
                    );
                    stack.apply_components(&patch).unwrap();
                }
                e.carried.set(Some(stack));
            }
            Self::Insert | Self::Invalid | Self::Set => {
                let mut stack = e.carried.get().unwrap().clone();
                let mut patch = mod_api::Compound::new();
                patch.insert(
                    "minecraft:map_post_processing".into(),
                    mod_api::Tag::String("lock".into()),
                );
                stack.apply_components(&patch).unwrap();
                if matches!(self, Self::Set) {
                    e.clicked.set(Some(stack));
                    e.carried.set(None);
                } else {
                    let left = e.clicked.safe_insert(Some(stack.clone()), 1);
                    if matches!(self, Self::Invalid) {
                        stack.set_count(65).unwrap();
                        e.carried.set(Some(stack));
                    } else {
                        e.carried.set(left);
                    }
                }
            }
        }
        e.cancellation_result = true;
        Flow::Cancel
    }
}

fn listening(route: Transfer, f: impl FnOnce()) {
    let mods = vec![ModEntry::new("map_transfer", Box::new(route))];
    mod_platform::testing::with_mods(mods.into(), f);
}

#[test]
#[ignore = "daily"]
fn local_map_handout_distinguishes_plain_pickup_and_rejected_staged_insert() {
    crate::entry::install_client_hooks();
    with_guests(|game| {
        let id = source(game);
        let maps = game.level_maps();
        let env = Env {
            maps: Some(&maps),
            ..game.menu_env()
        };
        let mut menu = Menu::new(Kind::Inventory);
        let pending = preview(id, 1);
        menu.set_slot(&env, 9, Some(pending.clone()));
        menu.click(&env, 9, 0, Input::Pickup).unwrap();
        assert_eq!(menu.carried.as_ref(), Some(&pending));
        assert!(menu.crafted_counts.is_empty());
        menu.click(&env, 9, 0, Input::Pickup).unwrap();
        listening(Transfer::Cursor, || {
            menu.click(&env, 9, 0, Input::Pickup).unwrap()
        });
        result(menu.carried.as_ref().unwrap(), id + 1, 1);
        listening(Transfer::Invalid, || {
            menu.click(&env, 10, 0, Input::Pickup).unwrap()
        });
        // The rejected edit falls back to the ordinary pickup, not a locked copy.
        result(menu.slot(10).unwrap(), id + 1, 1);
        assert_eq!(menu.crafted_counts.len(), 1);
        assert_eq!(menu.crafted_counts[0].1, 1);
        assert!(
            !menu.took_result(),
            "a hand-out did not consume the crafting grid"
        );
        assert!(
            maps.finish()
                .into_iter()
                .map(|m| m.reservation.id)
                .eq([id + 1])
        );
    });
}

/// Predict an ordinary right-click at the current state id. The server mod
/// changes only the components, so stale-state or count checks cannot rescue it.
#[test]
#[ignore = "daily"]
fn guest_map_handouts_correct_the_predicted_cursor_and_slot_on_the_wire() {
    use crate::game::native_stations_tests::sent;
    use horizon_client::lan::PlayerSender;
    use horizon_protocol::item::{Component, Hashed, component};
    use play::Clientbound as C;

    crate::entry::install_client_hooks();
    with_guests(|game| {
        let id = source(game);
        let mut original = ItemStack::new(MAP, 1);
        original.data_mut().map_id = Some(id);
        let (tx, rx) = std::sync::mpsc::channel();
        let hub = &mut game.lan.as_mut().unwrap().hub;
        let predicted = Hashed::of(&hub.stack(&Some(original.clone())).unwrap());
        hub.update_guest(12, |guest| {
            guest.sender = PlayerSender::new(tx, Default::default());
            guest.inventory[0] = Some(original);
        });
        let click = |game: &mut Game<'_>, slot, item, carried| {
            let state = game.lan.as_ref().unwrap().hub.guest(12).unwrap().menu_state;
            game.lan_guest_packet(
                12,
                play::Serverbound::ContainerClick(play::ContainerClick {
                    container: 0,
                    state,
                    slot,
                    button: 1,
                    input: 0,
                    changed: vec![(slot, item)],
                    carried,
                }),
            );
        };

        listening(Transfer::Scale, || click(game, 36, None, Some(predicted)));
        let packets = sent(&rx);
        let cursor = packets
            .iter()
            .find_map(|packet| match packet {
                C::SetCursorItem(p) => p.item.as_ref(),
                _ => None,
            })
            .expect("the client still carries the original map");
        assert_eq!(
            cursor.component(component::MAP_ID),
            Some(&Component::Int(id + 1))
        );
        assert_eq!(cursor.component(component::MAP_POST_PROCESSING), None);
        assert!(game.lan.as_ref().unwrap().hub.guest(12).unwrap().inventory[0].is_none());

        listening(Transfer::Insert, || {
            click(game, 37, Some(Hashed::of(cursor)), None)
        });
        let packets = sent(&rx);
        let placed = packets
            .iter()
            .find_map(|packet| match packet {
                C::ContainerSetSlot(p) if p.container == 0 && p.slot == 37 => p.item.as_ref(),
                _ => None,
            })
            .expect("the client placed the unlocked map");
        assert_eq!(
            placed.component(component::MAP_ID),
            Some(&Component::Int(id + 2))
        );
        assert_eq!(placed.component(component::MAP_POST_PROCESSING), None);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        assert!(guest.carried.is_none());
        result(guest.inventory[1].as_ref().unwrap(), id + 2, 1);
        assert_eq!(crafted(game), 2);

        // A correctly predicted ordinary move needs no correction and no award.
        click(game, 37, None, Some(Hashed::of(placed)));
        assert!(!sent(&rx).iter().any(|packet| matches!(
            packet,
            C::SetCursorItem(_) | C::ContainerSetSlot(_) | C::ContainerSetContent(_)
        )));
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        result(guest.carried.as_ref().unwrap(), id + 2, 1);
        assert!(guest.inventory[1].is_none());
        assert_eq!(crafted(game), 2);
    });
}

#[test]
#[ignore = "daily"]
fn guest_map_handouts_use_the_live_grid_equipment_and_hosted_menu() {
    crate::entry::install_client_hooks();
    with_guests(|game| {
        let id = source(game);
        let click = |game: &mut Game<'_>, container, slot, route| {
            listening(route, || {
                game.lan_guest_packet(
                    12,
                    play::Serverbound::ContainerClick(play::ContainerClick {
                        container,
                        state: 0,
                        slot,
                        button: 0,
                        input: 0,
                        changed: vec![],
                        carried: None,
                    }),
                );
            });
        };
        for (i, slot) in [5, 45, 1].into_iter().enumerate() {
            game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
                guest.carried = None;
                let pending = Some(preview(id, 1));
                match slot {
                    5 => guest.armor[0] = pending,
                    45 => guest.offhand = pending,
                    _ => guest.craft_grid[0] = pending,
                }
            });
            click(game, 0, slot, Transfer::Cursor);
            let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
            result(guest.carried.as_ref().unwrap(), id + 1 + i as i32, 1);
            assert_eq!(crafted(game), 1 + i as i32);
        }
        // Native chest menus delegate clicks to menu_clicked. A real ender chest
        // exercises the hub's hosted SlotView and its persistent container writeback.
        game.build_registries();
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(12, |guest| guest.ender_items.resize(27, None));
        let window = hub
            .open_menu_window(
                12,
                "minecraft:generic_9x3",
                None,
                horizon_core::nbt::Tag::String("test".into()),
                None,
                horizon_client::lan::menu::Slots::Ender,
                vec![None; 27],
                None,
            )
            .unwrap();
        click(game, window, 0, Transfer::Insert);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        assert!(guest.carried.is_none());
        result(guest.ender_items[0].as_ref().unwrap(), id + 4, 1);
        assert_eq!(
            game.with_map(id + 4, |m| (m.scale, m.locked)),
            Some((1, true))
        );
        game.lan.as_mut().unwrap().hub.update_guest(12, |guest| {
            guest.ender_items[1] = Some(preview(id, 1));
        });
        click(game, window, 1, Transfer::Cursor);
        click(game, window, 2, Transfer::Set);
        let guest = game.lan.as_ref().unwrap().hub.guest(12).unwrap();
        result(guest.ender_items[2].as_ref().unwrap(), id + 6, 1);
        assert_eq!(crafted(game), 6);
        assert_eq!(
            game.player_stat(game.player(13).unwrap(), StatType::Crafted, MAP),
            Some(0)
        );
    });
}
