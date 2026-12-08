import { SimpleMeshLayer } from '@deck.gl/mesh-layers'

export class VehicleMeshLayer<DataT> extends SimpleMeshLayer<DataT> {
  static layerName = 'VehicleMeshLayer'

  getShaders() {
    return {
      ...super.getShaders(),
      inject: {
        'vs:#main-end': 'vColor = vec4(colors * mix(vec3(1.0), instanceColors.rgb, texCoords.x), vColor.a * texCoords.y);',
      },
    }
  }
}

type Point = [number, number, number]
type Profile = [number, number][]
type Material = { rgb: Point; tint?: 1; opacity?: number }
const body: Material = { rgb: [1, 1, 1], tint: 1 }
const trim: Material = { rgb: [0.08, 0.10, 0.12] }
const glass: Material = { rgb: [0.09, 0.20, 0.29] }
const windowFrame: Material = { rgb: [0.38, 0.46, 0.51] }
const rubber: Material = { rgb: [0.035, 0.04, 0.045] }
const alloy: Material = { rgb: [0.48, 0.55, 0.60] }
const white: Material = { rgb: [1, 0.94, 0.78] }
const red: Material = { rgb: [1, 0.08, 0.05] }

type Face = (points: Point[], material: Material, opacities?: number[]) => void

function buildMesh(build: (face: Face) => void) {
  const positions: number[] = [], normals: number[] = [], colors: number[] = [], texCoords: number[] = [], indices: number[] = []
  const face: Face = (points, material, opacities) => {
    const [a, b, c] = points
    const u = b.map((v, i) => v - a[i]), v = c.map((n, i) => n - a[i])
    const n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
    const length = Math.hypot(...n)
    const first = positions.length / 3
    points.forEach((p, i) => {
      positions.push(...p)
      normals.push(n[0] / length, n[1] / length, n[2] / length)
      colors.push(...material.rgb)
      texCoords.push(material.tint ?? 0, opacities?.[i] ?? material.opacity ?? 1)
    })
    for (let i = 1; i + 1 < points.length; i++) indices.push(first, first + i, first + i + 1)
  }
  build(face)
  return {
    attributes: {
      positions: { size: 3, value: new Float32Array(positions) },
      normals: { size: 3, value: new Float32Array(normals) },
      colors: { size: 3, value: new Float32Array(colors) },
      texCoords: { size: 2, value: new Float32Array(texCoords) },
    },
    indices: { size: 1, value: new Uint16Array(indices) },
  }
}

function prism(face: Face, x0: number, x1: number, profile: Profile, material = body) {
  const left: Point[] = profile.map(([y, z]) => [x0, y, z])
  const right: Point[] = profile.map(([y, z]) => [x1, y, z])
  face([...left].reverse(), material)
  face(right, material)
  for (let i = 0; i < profile.length; i++) {
    const j = (i + 1) % profile.length
    face([left[i], left[j], right[j], right[i]], material)
  }
}

function box(face: Face, x0: number, x1: number, y0: number, y1: number, z0: number, z1: number, material = body) {
  prism(face, x0, x1, [[y0, z0], [y1, z0], [y1, z1], [y0, z1]], material)
}

function shadow(face: Face, width: number, length: number) {
  const at = (i: number, scale: number, z: number): Point => [
    Math.cos(i * Math.PI / 10) * width * scale,
    Math.sin(i * Math.PI / 10) * length * scale,
    z,
  ]
  for (let i = 0; i < 20; i++) {
    const a = at(i, 0.66, -0.025), b = at(i + 1, 0.66, -0.025)
    face([[0, 0, -0.025], a, b], rubber, [0.42, 0.28, 0.28])
    face([a, at(i, 1, -0.025), at(i + 1, 1, -0.025), b], rubber, [0.28, 0, 0, 0.28])
  }
}

function wheels(face: Face, halfWidth: number, radius: number, axles: number[]) {
  for (const axle of axles) {
    const circle = (r: number): Profile => Array.from({ length: 10 }, (_, i) => {
      const angle = i * Math.PI / 5
      return [axle + r * Math.cos(angle), radius + r * Math.sin(angle)]
    })
    for (const side of [-1, 1]) {
      const bounded = (part: number) => [side * (halfWidth - part), side * (halfWidth + part)].sort((a, b) => a - b)
      const [x0, x1] = bounded(radius * 0.4)
      prism(face, x0, x1, circle(radius), rubber)
      const outside = side > 0 ? x1 : x0
      const cap: Point[] = circle(radius * 0.48).map(([y, z]) => [outside + side * 0.006, y, z])
      face(side > 0 ? cap : cap.reverse(), alloy)
    }
  }
}

function sills(face: Face, width: number, y0: number, y1: number, radius: number, axles: number[]) {
  for (const side of [-1, 1]) {
    const [x0, x1] = side > 0 ? [width - 0.19, width] : [-width, -width + 0.19]
    let rear = y0
    for (const axle of axles) {
      const gap = radius + 0.10
      box(face, x0, x1, rear, axle - gap, 0.38, 0.87)
      prism(face, x0, x1, [[axle - gap, 0.38], [axle - gap * 0.72, 0.68], [axle - gap * 0.45, 0.87], [axle - gap, 0.87]], trim)
      prism(face, x0, x1, [[axle + gap * 0.45, 0.87], [axle + gap * 0.72, 0.68], [axle + gap, 0.38], [axle + gap, 0.87]], trim)
      rear = axle + gap
    }
    box(face, x0, x1, rear, y1, 0.38, 0.87)
  }
}

function glazing(face: Face, outline: Point[], lift: Point) {
  const center = outline[0].map((_, axis) =>
    outline.reduce((sum, point) => sum + point[axis], 0) / outline.length)
  const pane: Point[] = outline.map(([x, y, z]) => [
    x * 0.9 + center[0] * 0.1 + lift[0],
    y * 0.9 + center[1] * 0.1 + lift[1],
    z * 0.9 + center[2] * 0.1 + lift[2],
  ])
  for (let i = 0; i < outline.length; i++) {
    const next = (i + 1) % outline.length
    face([outline[i], outline[next], pane[next], pane[i]], windowFrame)
  }
  face(pane, glass)
}

function sideWindow(face: Face, halfWidth: number, shape: Profile) {
  for (const side of [-1, 1]) {
    const points: Point[] = shape.map(([y, z]) => [side * (halfWidth + 0.018), y, z])
    glazing(face, side > 0 ? points : points.reverse(), [-side * 0.009, 0, 0])
  }
}

function endWindow(face: Face, width: number, lower: [number, number], upper: [number, number], end: 1 | -1) {
  const [y0, z0] = lower, [y1, z1] = upper
  const point = (x: number, t: number): Point =>
    [x, y0 + (y1 - y0) * t + end * 0.024, z0 + (z1 - z0) * t]
  const outline = [point(-width, 0.08), point(-width * 0.88, 0.92), point(width * 0.88, 0.92), point(width, 0.08)]
  glazing(face, end === 1 ? outline : outline.reverse(), [0, -end * 0.012, 0])
}

function mirrors(face: Face, width: number, y: number, z: number) {
  for (const side of [-1, 1]) {
    const span = (a: number, b: number): [number, number] =>
      side > 0 ? [width + a, width + b] : [-width - b, -width - a]
    box(face, ...span(-0.02, 0.20), y - 0.035, y + 0.035, z, z + 0.055, trim)
    box(face, ...span(0.14, 0.32), y - 0.10, y + 0.10, z, z + 0.19, trim)
    box(face, ...span(0.16, 0.30), y - 0.115, y - 0.10, z + 0.035, z + 0.16, alloy)
  }
}

function lights(face: Face, width: number, front: number, back: number, zFront: number, zBack: number) {
  for (const [x0, x1] of [[-width, -width * 0.63], [width * 0.63, width]]) {
    box(face, x0 - 0.025, x1 + 0.025, front - 0.07, front + 0.02, zFront - 0.025, zFront + 0.185, trim)
    box(face, x0 - 0.025, x1 + 0.025, back - 0.02, back + 0.07, zBack - 0.025, zBack + 0.22, trim)
    box(face, x0, x1, front + 0.02, front + 0.045, zFront, zFront + 0.16, white)
    box(face, x0, x1, back - 0.045, back - 0.02, zBack, zBack + 0.19, red)
  }
}

export const VEHICLE_MESHES = {
  van: { length: 5, height: 2.2, mesh: buildMesh(face => {
    shadow(face, 1.38, 2.78)
    const axles = [-1.52, 1.59]
    wheels(face, 0.91, 0.37, axles)
    sills(face, 1, -2.49, 2.49, 0.37, axles)
    prism(face, -1, 1, [[-2.49, 0.86], [2.49, 0.86], [2.46, 1.05], [1.84, 1.24], [1.21, 2.09], [0.96, 2.2], [-2.28, 2.2], [-2.49, 1.98]])
    endWindow(face, 0.90, [1.84, 1.24], [1.21, 2.09], 1)
    endWindow(face, 0.86, [-2.49, 1.38], [-2.49, 1.96], -1)
    sideWindow(face, 1, [[0.34, 1.39], [1.62, 1.39], [1.24, 1.99], [0.34, 1.99]])
    sideWindow(face, 1, [[-0.68, 1.39], [0.22, 1.39], [0.22, 1.99], [-0.68, 1.99]])
    mirrors(face, 1, 1.52, 1.37)
    box(face, -0.99, 0.99, 2.40, 2.51, 0.53, 0.77, trim)
    box(face, -0.99, 0.99, -2.52, -2.4, 0.53, 0.72, trim)
    lights(face, 0.94, 2.48, -2.49, 0.86, 1.22)
  }) },
  truck: { length: 16, height: 3.8, mesh: buildMesh(face => {
    shadow(face, 1.72, 8.5)
    wheels(face, 1.1, 0.57, [-6.6, -5.38, -4.16, 3.75, 4.94, 6.92])
    box(face, -0.79, 0.79, -7.9, 7.75, 0.66, 1.15, trim)
    box(face, -1.25, 1.25, -7.97, 2.95, 1.35, 3.8)
    box(face, -1.27, 1.27, -7.98, 3, 1.32, 1.5, alloy)
    prism(face, -1.16, 1.16, [[3.43, 1.09], [7.94, 1.09], [7.94, 1.92], [7.06, 2.1], [6.49, 3.07], [5.79, 3.53], [3.43, 3.53]])
    endWindow(face, 1.04, [7.06, 2.1], [6.49, 3.07], 1)
    sideWindow(face, 1.16, [[5.39, 2.16], [6.84, 2.16], [6.42, 3.02], [5.39, 3.02]])
    sideWindow(face, 1.16, [[3.76, 2.52], [4.65, 2.52], [4.65, 3.06], [3.76, 3.06]])
    mirrors(face, 1.16, 6.77, 2.17)
    for (const [x0, x1] of [[-1.36, -1.19], [1.19, 1.36]]) {
      box(face, x0, x1, 4.6, 4.8, 1.26, 3.7, alloy)
      box(face, x0, x1, 4.54, 4.81, 3.7, 3.78, trim)
      box(face, x0, x1, 5.0, 6.08, 0.78, 1.17, alloy)
    }
    box(face, -1.19, 1.19, 7.72, 7.97, 0.8, 1.09, trim)
    box(face, -0.66, 0.66, 7.935, 7.965, 1.19, 1.88, trim)
    lights(face, 1.13, 7.94, -7.97, 1.29, 1.43)
  }) },
  field_service: { length: 5.3, height: 1.96, mesh: buildMesh(face => {
    shadow(face, 1.35, 2.9)
    const axles = [-1.63, 1.62]
    wheels(face, 0.88, 0.37, axles)
    sills(face, 0.97, -2.62, 2.62, 0.37, axles)
    prism(face, -0.97, 0.97, [[-0.81, 0.85], [2.62, 0.85], [2.6, 1.01], [1.52, 1.17], [0.93, 1.85], [-0.63, 1.85], [-0.81, 1.53]])
    endWindow(face, 0.87, [1.52, 1.17], [0.93, 1.85], 1)
    endWindow(face, 0.79, [-0.81, 1.53], [-0.63, 1.85], -1)
    sideWindow(face, 0.97, [[0.27, 1.26], [1.29, 1.26], [0.87, 1.75], [0.27, 1.75]])
    sideWindow(face, 0.97, [[-0.55, 1.26], [0.18, 1.26], [0.18, 1.75], [-0.55, 1.75]])
    mirrors(face, 0.97, 1.26, 1.24)
    box(face, -0.96, 0.96, -2.62, -0.82, 0.86, 0.99, trim)
    box(face, -0.97, -0.79, -2.62, -0.82, 0.98, 1.3)
    box(face, 0.79, 0.97, -2.62, -0.82, 0.98, 1.3)
    box(face, -0.79, 0.79, -2.62, -2.48, 0.98, 1.3)
    for (const [x0, x1] of [[-0.81, -0.71], [0.71, 0.81]]) {
      prism(face, x0, x1, [[-1.27, 1.25], [-1.15, 1.25], [-0.9, 1.96], [-1.02, 1.96]], alloy)
    }
    box(face, -0.81, 0.81, -1.02, -0.9, 1.86, 1.96, alloy)
    box(face, -0.95, 0.95, 2.5, 2.65, 0.52, 0.77, trim)
    lights(face, 0.92, 2.60, -2.62, 0.85, 1.06)
  }) },
}

export type VehicleShape = keyof typeof VEHICLE_MESHES
