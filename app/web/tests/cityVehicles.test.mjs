import assert from 'node:assert/strict'
import { test } from 'node:test'
import { cityVehicles } from '../src/lib/cityVehicles.ts'

const scene = (coordinates, selected = null, project = ([x, y]) => ({ x, y })) => {
  const markers = coordinates.map((_, index) => ({ index, id: index, type: index % 2 ? 'truck' : 'van', rego: String(index) }))
  const { groups, labels } = cityVehicles(markers, Float64Array.from(coordinates.flat()), selected, 200, 100, project)
  return {
    meshes: Object.fromEntries(Array.from(groups, ([type, group]) => [type, group.map(d => d.id)])),
    labels: labels.map(d => d.id),
  }
}

test('culls outside the padded viewport while keeping selected vehicles', () => {
  assert.deepEqual(scene([[10, 10], [-80, -80], [281, 20], [500, 20]], 3), {
    meshes: { van: [0], truck: [3, 1] }, labels: [3, 0, 1],
  })
})

test('thins nearby labels across cell boundaries and gives selection priority', () => {
  assert.deepEqual(scene([[61, 25], [62, 26], [124, 26]], 1), {
    meshes: { van: [0, 2], truck: [1] }, labels: [1, 2],
  })
})

test('returns empty layers for no markers, invalid coordinates, and invalid projections', () => {
  assert.deepEqual(scene([]), { meshes: {}, labels: [] })
  assert.deepEqual(scene([[0, Infinity], [0, 91], [0, 0]], null, () => ({ x: NaN, y: 0 })), { meshes: {}, labels: [] })
})
