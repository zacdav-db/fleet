local car = require("car")
local measure = require("lib/measure")
local sequence = require("lib/sequence")

local preference = {
  motorway = 1.40, motorway_link = 1.30, trunk = 1.30, trunk_link = 1.20,
  primary = 1.20, primary_link = 1.10, secondary = 1.0,
  tertiary = 0.78, unclassified = 0.66, residential = 0.49,
  living_street = 0.35, service = 0.57, track = 0.35
}

local function setup()
  local profile = car.setup()
  profile.vehicle_height = 4.3
  profile.vehicle_width = 2.5
  profile.vehicle_length = 19.0
  profile.vehicle_weight = 42500
  profile.properties.left_hand_driving = true
  profile.properties.max_speed_for_map_matching = 100 / 3.6
  profile.access_tags_hierarchy = sequence {"hgv", "motor_vehicle", "vehicle", "access"}
  profile.restrictions = sequence {"hgv", "motor_vehicle", "vehicle"}
  profile.avoid.ferry = true
  return profile
end

local function process_node(profile, node, result, relations)
  car.process_node(profile, node, result, relations)
  local height = measure.get_max_height(node:get_value_by_key("maxheight"), node)
  local weight = measure.get_max_weight(node:get_value_by_key("maxweight"))
  if (height and height < profile.vehicle_height) or (weight and weight < profile.vehicle_weight) then
    result.barrier = true
  end
end

local function process_way(profile, way, result, relations)
  if way:get_value_by_key("route") == "ferry" then
    return
  end
  car.process_way(profile, way, result, relations)
  local highway = way:get_value_by_key("highway")
  local factor = preference[highway] or 0.65
  if way:get_value_by_key("hgv") == "designated" then
    factor = factor * 1.15
  end
  local hgv_speed = tonumber(way:get_value_by_key("maxspeed:hgv")) or 100
  local forward = tonumber(way:get_value_by_key("maxspeed:hgv:forward")) or hgv_speed
  local backward = tonumber(way:get_value_by_key("maxspeed:hgv:backward")) or hgv_speed
  if result.forward_speed > 0 and result.forward_mode ~= mode.inaccessible then
    local speed = math.min(result.forward_speed, forward, 100)
    result.forward_rate = result.forward_rate * factor * speed / result.forward_speed
    result.forward_speed = speed
  end
  if result.backward_speed > 0 and result.backward_mode ~= mode.inaccessible then
    local speed = math.min(result.backward_speed, backward, 100)
    result.backward_rate = result.backward_rate * factor * speed / result.backward_speed
    result.backward_speed = speed
  end
end

return {setup = setup, process_way = process_way, process_node = process_node, process_turn = car.process_turn}
