#pragma once
namespace ui {
class Widget {
public:
    int width;
    void draw();
    int area() const { return width * width; }
};
}
