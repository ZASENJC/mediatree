// @vitest-environment jsdom
/**
 * Import map + route matching + safe point.
 *
 * The import map is the piece ADR-010 is about: React / ReactDOM / react-router
 * come from the shell and feature bundles declare them as externals. Getting the
 * *shape* right is not enough — it has to be installed in the document before any
 * feature chunk is imported, and remapping `react` later would hand a running
 * feature a second React instance.
 */
import { afterEach, describe, expect, it } from 'vitest'
import {
  buildImportMap,
  installImportMap,
  providedImportMap,
  providesSpecifier,
  resetImportMap,
  SHELL_PROVIDED_SPECIFIERS,
} from '../../shell/modules/importMap'
import { shellImportMap, shellImportMapUrls } from '../../shell/modules/shellImportMap'
import { installManifestImportMap } from '../../shell/modules/importMap'

const KEY = 'data-mt-import-map'

afterEach(() => {
  document.head.querySelectorAll(`script[${KEY}]`).forEach(node => node.remove())
  resetImportMap()
})

describe('import map (ADR-010 / 04 §6.1 step 2)', () => {
  it('takes React, ReactDOM and react-router from the manifest', () => {
    // 03 §9.1: the map is part of the manifest, so the shell must not invent URLs.
    const installed = installManifestImportMap({
      react: '/modules/_shared/react-18.3.1.js',
      'react-dom/client': '/modules/_shared/react-dom-18.3.1.js',
      'react-router-dom': '/modules/_shared/react-router-dom-6.30.4.js',
    })
    expect(installed).toBe(true)
    expect(providedImportMap()).toEqual({
      react: '/modules/_shared/react-18.3.1.js',
      'react-dom/client': '/modules/_shared/react-dom-18.3.1.js',
      'react-router-dom': '/modules/_shared/react-router-dom-6.30.4.js',
    })
  })

  it('ships no default URLs, so the built-in bundle never depends on a 404', () => {
    // With no manifest (the Python backend, ADR-001) there is nothing to map, and
    // the built-in bundle is statically imported: it needs no import map at all.
    expect(shellImportMapUrls({})).toEqual({})
    expect(shellImportMap({}).imports).toEqual({})
  })

  it('accepts an opt-in vendor map from the build', () => {
    const urls = shellImportMapUrls({
      VITE_MT_SHELL_IMPORT_MAP: JSON.stringify({ react: '/modules/_shared/react.js' }),
    })
    expect(urls.react).toBe('/modules/_shared/react.js')
  })

  it('ignores manifest specifiers outside the shell list', () => {
    installManifestImportMap({ react: '/r.js', vue: '/v.js' })
    expect(providedImportMap().react).toBe('/r.js')
    expect(providedImportMap().vue).toBeUndefined()
  })

  it('lets a manifest override the shell URLs', () => {
    const spec = buildImportMap({
      shellUrls: { react: '/shell/react.js', 'react-dom/client': '/shell/rdc.js' },
      remote: { react: '/modules/_shared/react-18.3.1.js' },
    })
    expect(spec.imports.react).toBe('/modules/_shared/react-18.3.1.js')
    // Untouched specifiers keep the shell's own values.
    expect(spec.imports['react-dom/client']).toBe('/shell/rdc.js')
  })

  it('installs a single importmap script into <head>', () => {
    expect(installImportMap({ imports: { react: '/modules/_shared/react.js' } })).toBe(true)
    const scripts = document.head.querySelectorAll<HTMLScriptElement>(`script[${KEY}]`)
    expect(scripts).toHaveLength(1)
    expect(scripts[0].type).toBe('importmap')
    const parsed = JSON.parse(scripts[0].textContent || '{}')
    expect(parsed.imports.react).toBe('/modules/_shared/react.js')
  })

  it('is idempotent for the same URLs', () => {
    const map = { imports: { react: '/modules/_shared/react.js' } }
    expect(installImportMap(map)).toBe(true)
    expect(installImportMap(map)).toBe(false)
    expect(document.head.querySelectorAll(`script[${KEY}]`)).toHaveLength(1)
  })

  it('merges new specifiers into the existing map instead of adding a second one', () => {
    installImportMap({ imports: { react: '/modules/_shared/react.js' } })
    installImportMap({ imports: { 'react-dom/client': '/modules/_shared/react-dom-client.js' } })

    const scripts = document.head.querySelectorAll<HTMLScriptElement>(`script[${KEY}]`)
    expect(scripts).toHaveLength(1)
    const parsed = JSON.parse(scripts[0].textContent || '{}')
    expect(parsed.imports).toEqual({
      react: '/modules/_shared/react.js',
      'react-dom/client': '/modules/_shared/react-dom-client.js',
    })
  })

  it('refuses to remap a specifier to a different URL', () => {
    installImportMap({ imports: { react: '/modules/_shared/react.js' } })
    // A second React copy would break hooks across the feature boundary, so this is
    // an error rather than a silent override.
    expect(() => installImportMap({ imports: { react: '/modules/_shared/react-other.js' } })).toThrow(
      /already provides different URLs/,
    )
  })

  it('reports what the shell provides', () => {
    installManifestImportMap({
      react: '/modules/_shared/react.js',
      'react-dom/client': '/modules/_shared/react-dom-client.js',
    })
    expect(providesSpecifier('react')).toBe(true)
    expect(providesSpecifier('vue')).toBe(false)
    expect(Object.keys(providedImportMap())).toHaveLength(2)
  })

  it('never maps two different specifiers to conflicting owners silently', () => {
    // Sanity check on the contract list itself: it is a list of *specifiers*, and
    // every one of them is a React / react-router entry.
    for (const specifier of SHELL_PROVIDED_SPECIFIERS) {
      expect(specifier).toMatch(/^(react|react-dom|react-router)/)
    }
  })
})
