---
description: Put a picture behind the code and the tool windows.
---

# Background image

Feather can show a picture behind the code and the tool windows. It lies on the background color and under the text.

## Choose a picture

Open Settings with `Ctrl+Alt+S`, then **Appearance & Behavior**, **Appearance**, and click **Background Image...**. Other ways lead to the same dialog:

* Press `Ctrl+Shift+A` and choose **Set Background Image**.
* Right-click a picture in the Project window, or in the editor when it is open, and choose **Set Background Image**.

Enter the whole path of the picture, or click **Browse...**. An address on the web works too, if it starts with `https://` or `http://`. A preview shows what you get. Click **OK** to keep it, or **Cancel** to change nothing.

![The Background Image dialog with the path of a picture, the opacity, the fill and a preview](../.gitbook/assets/background-image.png)

The dialog has two tabs, and each has a picture of its own:

| Tab | Where the picture is seen |
| --- | --- |
| **Editor and Tools** | Behind the editor and the tool windows |
| **Empty Frame** | In the window while no file is open, and on the welcome screen |

Menus, dialogs, messages, the main toolbar and the status bar keep their plain background.

## Options

| Option | What it does |
| --- | --- |
| **Opacity** | How much of the picture is seen, from 0 to 100. It starts with 15, so that the text stays easy to read. |
| **Fill** | **One Copy** shows the picture in its own size. **Scale** makes it large enough to cover the window and keeps its shape. **Tile** puts copies side by side. |
| **Place** | Where the picture lies: in the middle, at a side or in a corner. With **Scale** it decides which part is kept when the picture has another shape. **Tile** has no place. |
| **Mirror left and right**, **Mirror top and bottom** | Turns the picture around. |
| **This project only** | Keeps the picture in the settings of the project. It wins over your own picture there. It is there when a project folder is open. |

With the keyboard, `Tab` goes from option to option. The arrow keys change the opacity and the place, and `Page Up` and `Page Down` change the opacity by 10.

To take a picture away, open its tab and click **Clear and Close**.

## Which pictures work

PNG, JPEG, WebP, GIF, BMP, TIFF, ICO and QOI. Of a moving picture, only the first frame is shown. A file can have up to 64 MB, a side up to 8192 pixels, and the whole picture up to 40 million pixels.

When a picture cannot be read, a message says why, and the window has its plain background. When you change the picture file, Feather shows the new picture by itself. To load a picture from the web again, open the dialog and click **OK**.

## Pictures of a project

A project can come from somebody else, so there are two rules for the pictures in its settings:

* Nothing is loaded before you trust the project.
* An address on the web is never loaded. Only your own settings can name one.

A picture from the web is kept in the cache folder of Feather, so it is there without a connection too.

## In the settings file

```json
{
  "background_image": {
    "editor_and_tools": {
      "image": "C:/Pictures/lake.jpg",
      "opacity": 20,
      "fill": "scale",
      "place": "center"
    }
  }
}
```

The other picture has the key `empty_frame`. `fill` is `once`, `scale` or `tile`. `place` is `center`, `top`, `bottom`, `left`, `right`, `top_left`, `top_right`, `bottom_left` or `bottom_right`. `mirror_horizontally` and `mirror_vertically` are `true` or `false`. In the settings of a project, a path can start at the folder of the project.
