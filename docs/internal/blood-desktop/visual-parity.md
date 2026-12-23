# How the pictures compare

Both apps can draw any screen from made-up data, off-screen, by scene name. The Rune app's pictures (341, at
1440 x 900) are the reference. `dev/parity` draws the Blood app's scene of the same name, measures the
difference and lays the pairs out on contact sheets for the eye. The eye decides: the number only says where
to look.

- Pictures of Classic, the older view, are out of scope and not compared. SnapShots exist on macOS
  only. Voice does too, but its pictures are drawn anywhere.
- The reference was taken from the Rune app seven commits before the version ported in Mission Control
  (`98cea06b0`, ported: `de2f4ccaf`). Where they differ, the source is right.
- Text is shaped and drawn by another engine (HarfBuzz and FreeType, against Rune's), so single pixels at the
  edges of letters always differ.

## Results

<!-- parity: dev/parity --write -->
Not measured yet: the areas are being merged.
<!-- end of parity -->
