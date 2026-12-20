<!--
Copyright © The Daybrite Project
SPDX-License-Identifier: CC-BY-SA-4.0
-->

# Map Demo

The demo and test app for [`day-piece-map`](..): one page with the map.

The picker at the top chooses where the style comes from. OpenFreeMap's and VersaTiles' styles are
the real thing: OpenStreetMap data for the whole planet, no key, over the network. The built-in
sample is a small island drawn by hand in the piece's `sample` module and served from inside the
app through `day-part-http`'s interception, as a MapLibre style and vector tiles encoded on
request, so the walkthrough draws the same map on every target without a network. The recorded
Liberty entry is the real style around Trafalgar Square, answered from the recording in the
piece's test data, also with no network. The second picker chooses the language of the labels.

The buttons fly between the two markers each source puts down, fit both into view, turn the map
by 45° and bring it back to north. The readout under the map (status, position, bearing, what
the last frame drew, what the last tap found, the attribution) is what the walkthrough drives
and asserts on; the map itself is a canvas, so the screenshots are what show it.

Pan with a drag, a two-finger scroll or a wheel; zoom with a pinch, a trackpad magnify, or
Control and the wheel; turn with a two-finger twist; double-tap to zoom in on a spot, or tap
and then drag up or down from the same spot to zoom with one finger; tap a marker or the map to
see what is there. A swipe glides on after the finger lifts, and so does a pinch released at
speed.

## Run it

```sh
day doctor
day launch -t macos-appkit --script dayscript/demo.yaml
day launch -t ios-uikit
day launch -t web-dom
```

`Day.toml` lists the targets the piece supports; pass any of them to `-t`. The walkthrough switches
to the built-in sample, taps its marker, flies, fits, turns, twists, zooms out to the island,
drags, pinches and pans it, switches to the recorded Liberty style and taps London, and saves
screenshots under `build/day/screenshots/`.

## Native providers

The provider picker offers OpenStreetMap and Apple Maps on iOS/macOS, and OpenStreetMap and Google Maps
on Android. Other platforms use OpenStreetMap through Day’s canvas renderer. The shared camera and markers survive switching;
style, language, and tile diagnostics apply only to the canvas renderer. Switching back remounts its renderer.

To compare the providers on one device, pick one and press Benchmark. A 12-second tour circles the
map and zooms in and out by a level, writing the shared camera once per display frame. It then
reports how many frames reached the screen, how many frames the canvas drew, CPU time (100% is
one core) and the peak memory footprint. The live readout beside the button shows the same
figures each second. Run each provider twice: the first tour also fetches tiles.

World Tour flies from Boston eastward around the world through 35 capitals and back, zooming out
to travel and in to show each city. It moves the shared camera itself, a step each display frame,
so every provider follows the same path and can be switched mid-flight. The button pauses and
resumes the tour; dragging, pinching or scrolling the map pauses it too, and it resumes from
wherever the map was left. `dayscript/tour.yaml` checks that, offline on the island.

Apple uses the system MapKit framework without a service key. For Google Maps, configure
`com.google.android.geo.API_KEY` in `platform/android/AndroidManifest.xml` and run on a device
with Google Play services. The demo uses Skip Showcase's development sample key so the two
providers can be compared immediately. Configure your own Android-restricted key for your app.
See the [provider setup and API guide](../README.md).

`dayscript/google.yaml` checks live Google Maps loading, camera controls, and switching away
and back. It requires network access and a key authorized for the app. Run it with
`day launch -t android-material --script dayscript/google.yaml --keep-alive` from `demo/`.
